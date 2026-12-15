//! Router: negotiated-congestion ("PathFinder") rip-up and reroute on top of any
//! [`WavefrontSolver`].
//!
//! * Pads are hard obstacles (grid `owner`); routed copper is **not** — nets may overlap
//!   while they negotiate.
//! * Each routed net has two *footprints*:
//!   - track footprint: cells where another net's centre line would violate clearance
//!     (within the track keep-out of our centre line, within the via keep-out of our vias);
//!   - via footprint: cells where another net's **via** would violate clearance (within the
//!     via keep-out of our centre line on any layer — through vias span all layers).
//!
//!   `occ[c]` / `vocc[c]` count how many nets' footprints cover cell `c`.
//! * A net is in **conflict** if its centre line is in another net's track footprint or one
//!   of its vias is in another net's via footprint. Both nets of a conflict are rerouted.
//! * Cost of entering a cell: `SCALE · (1 + history) · (1 + present · occ_others)`;
//!   a via additionally pays `SCALE · (1 + history) · present · vocc_others` (grid
//!   `via_penalty`), so negotiation also sees via clearance.
//!   After every iteration conflicted cells gain history and `present` grows, so nets
//!   that have alternatives move away until nobody conflicts (McMurchie & Ebeling, 1995).
//! * Iteration 0 routes all nets; later iterations rip up and reroute only conflicted
//!   or failed nets.
//! * Nets still in conflict when the iteration budget runs out are reported as failed
//!   and left out of the output, so the result is clearance-clean on the grid.
//! * Pad keep-outs that depend on who is routing are hard and lifted only for the pad's
//!   own net: no via closer than `clearance + via_radius` to another net's pad (grid
//!   `via_penalty = INF`, on every layer: vias are through), and for nets wider than the
//!   default track no centre line closer than `clearance + max_width / 2` to another
//!   net's pad (the grid's pad rings are sized for the default width).
//!
//! * Tracks and vias that are on the board before routing are hard obstacles like pads and
//!   are never moved. Pads they already join are one terminal, and their own net may
//!   connect anywhere on them (see [`terminals`]).
//! * Keep-out areas are hard for every net: blocked cells for tracks, bans for vias.
//!
//! TODO(phase 1): track–track footprints test cell centres only; a track end next to
//! another net's segment can be up to ~16 µm short (see `RoutingGrid::track_keepout`).
//! Not seen on the reference boards; the DRC in `sigil bench` would report it.
//!
//! Per net, a Steiner-ish tree grows from the first pad: each wavefront starts from the
//! whole tree and connects the nearest unconnected pad.

use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use sigil_core::{Board, LayerId, NetId, Nm, Point, Track, Via};
use tracing::{debug, info};

use crate::{
    CellIdx, DistanceField, RouteError, RoutingGrid, WaveRequest, WavefrontSolver, WindowProblem,
    grid::{BLOCKED, NO_OWNER, Stroke, existing_copper},
    parallel::{Executor, Fork, SyncSolver, block_ready},
    solver::{INF, NO_DIR, dir_slot, dir_states, neighbours, step_cost, step_dir, turn_cost},
};

/// Fixed-point scale of the cost of one free cell.
const SCALE: f32 = 10.0;
/// Per-cell cost cap: keeps path sums far from `u32::MAX` (paths of up to ~4000 cells).
const MAX_CELL_COST: f32 = 1_000_000.0;
/// Margin (cells) around a net's terminals when grouping nets into batches.
pub const BATCH_MARGIN: u32 = 10;
/// Via clean-up with batches: nets whose candidates are searched against one state.
const CLEANUP_GROUP: usize = 8;
/// Pad keep-out shared by pads of several nets (or a net-less pad): banned for everyone.
const MULTI: u32 = u32::MAX - 1;

#[derive(Debug, Clone)]
pub struct RouteOptions {
    /// Grid pitch. `None` = derived from design rules: (track_width + clearance) / 2.
    pub pitch: Option<Nm>,
    /// Cost of a layer change, in free cells.
    pub via_cost: u32,
    /// PathFinder iteration budget (iteration 0 = initial routing).
    pub max_iterations: u32,
    /// Initial weight of present congestion.
    pub present_factor: f32,
    /// Multiplier applied to `present_factor` after every iteration.
    pub present_growth: f32,
    /// History added to a conflicted cell after every iteration (in free-cell units).
    pub history_factor: f32,
    /// Extra cost of a step against the layer's preferred direction, in free cells.
    /// Copper layers alternate horizontal (F.Cu) / vertical / horizontal / …
    pub wrong_way_cost: f32,
    /// Via clean-up after convergence: passes over the nets with vias, each rerouted
    /// with this layer-change cost (in free cells) against everyone else's fixed copper;
    /// kept only if conflict-free with fewer vias. `0` passes = off.
    pub cleanup_passes: u32,
    pub cleanup_via_cost: u32,
    /// Nets routed against one congestion snapshot (ADR-0002): within a batch no net
    /// sees the others' new copper, as on a GPU that routes them all in one dispatch.
    /// `1` = classic sequential PathFinder (every net sees the ones before it).
    /// A batch only takes nets whose terminal bounding boxes, grown by
    /// [`BATCH_MARGIN`] cells, are pairwise disjoint: nets that compete for the same
    /// space in one snapshot move away from each other together and oscillate.
    pub batch: u32,
    /// Batching rule, ADR-0002 experiment: let windows of a batch overlap and keep apart
    /// only nets that conflicted *with each other* in the previous iteration.
    pub batch_overlap: bool,
    /// Search window (ADR-0002): bounding box of the net's tree and unconnected
    /// terminals, grown by this many cells. Grows by the same amount for a net after
    /// every iteration it ends in conflict (as VPR grows bounding boxes; doubling made
    /// windows cover ~90 % of z80). A search that reaches no terminal is repeated on the whole grid.
    /// `None` = always the whole grid.
    pub window_margin: Option<u32>,
    /// With `window_margin`: window around *one connection* — the unconnected terminal
    /// nearest to the tree (Manhattan, ignoring layers) and the nearest tree cell — not
    /// around the whole tree and every unconnected terminal. Big nets otherwise get
    /// windows as large as the board.
    pub connection_window: bool,
    /// Upper bound for a grown window margin (cells); `None` = unbounded. Smaller windows
    /// mean less work per GPU dispatch but more vias. The via clean-up always searches
    /// the whole grid.
    pub window_max_margin: Option<u32>,
    /// Connection-based routing (ADR-0002): a net's terminals are split into 2-pin
    /// connections along a minimum spanning tree (Manhattan between pads) and every
    /// connection is searched at once, terminal to terminal, against the same snapshot —
    /// instead of growing a tree one connection after another. This is the parallelism a
    /// batched GPU needs; it gives up Steiner sharing inside a net. With
    /// `window_margin` each connection's window is the box of its two terminals.
    /// The via clean-up still grows trees.
    pub connections: bool,
    /// 45° steps (8-neighbourhood in the plane; see `solver::step_cost`). Diagonal
    /// segments stay clear of pads because a step may not cut past an impassable cell,
    /// and of other nets through wider footprints (see [`footprints`]).
    pub diagonal: bool,
    /// Extra cost of a 45° step, in free cells (on top of its `√2` length).
    pub diagonal_cost: f32,
    /// Cost of a 90° bend between consecutive in-plane steps, in free cells (a 45° bend
    /// costs half, a 135° one 1.5×). `0` = off. The search then runs on
    /// (cell, direction) states (ADR-0004): CPU A* only.
    pub bend_cost: f32,
    /// Variation of the net order (see [`crate::optimize`]). `0` = nets by increasing
    /// terminal half-perimeter (the deterministic default); any other value scales each
    /// net's half-perimeter by a pseudo-random factor in `[1/√2, √2]` before sorting, so
    /// nets of similar size swap places. Results move by ±15 % in vias with the order
    /// alone, which is what [`crate::optimize`] searches over.
    pub seed: u64,
    /// Geometric post-pass on the emitted copper ([`crate::smooth`]): 45° corners and
    /// straightened staircases where they are shorter and keep clearance.
    pub smooth: bool,
    /// Clean-up also takes a reroute with as many vias and a shorter path, and visits
    /// nets without vias: Freerouting-style optimisation against fixed copper.
    pub cleanup_length: bool,
}

impl Default for RouteOptions {
    fn default() -> Self {
        Self {
            pitch: None,
            via_cost: 30,
            max_iterations: 40,
            present_factor: 0.5,
            present_growth: 1.5,
            history_factor: 1.0,
            wrong_way_cost: 0.5,
            cleanup_passes: 4,
            cleanup_via_cost: 200,
            // Jacobi batches of 16 with conflict pairs apart: on z80/m68k the same mean
            // quality as one net at a time (2026-12-14, 8 seeds), and their nets can be
            // routed in parallel (ADR-0006).
            batch: 16,
            batch_overlap: true,
            window_margin: None,
            connection_window: false,
            window_max_margin: None,
            connections: false,
            diagonal: false,
            diagonal_cost: 0.0,
            bend_cost: 0.0,
            seed: 0,
            smooth: true,
            cleanup_length: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RouteResult {
    pub tracks: Vec<Track>,
    pub vias: Vec<Via>,
    pub routed: Vec<NetId>,
    /// Unreachable nets plus nets still in conflict at the end.
    pub failed: Vec<NetId>,
    /// Number of wavefront expansions (solver calls) — the unit of work we optimise.
    pub expansions: u32,
    /// Batches routed in PathFinder iterations (see [`RouteOptions::batch`]); with
    /// `batch == 1` equal to the number of net reroutes.
    pub batches: u32,
    /// Searches repeated on the whole grid because no terminal was inside the window.
    pub window_fallbacks: u32,
    /// PathFinder searches (not the via clean-up) and the sum of their window sizes in
    /// cells (whole grid when unwindowed) — the work a batched GPU would do.
    pub pf_searches: u32,
    pub pf_window_cells: u64,
    /// Cells of the routing grid.
    pub grid_cells: u64,
    /// PathFinder iterations run.
    pub iterations: u32,
    /// Nets in conflict after the last iteration (subset of `failed`).
    pub conflicts: usize,
    /// Nets routed on parallel workers (ADR-0006).
    pub parallel_nets: u32,
    /// Counters of the sweep prototype, when it was the solver.
    pub sweep: Option<crate::SweepStats>,
}

impl RouteResult {
    /// Append the routed copper to `board`.
    pub fn apply(&self, board: &mut Board) {
        board.tracks.extend(self.tracks.iter().cloned());
        board.vias.extend(self.vias.iter().cloned());
    }
}

struct NetState {
    id: NetId,
    terminals: Vec<Vec<CellIdx>>,
    paths: Vec<Vec<CellIdx>>,
    /// Deduplicated cells of the track footprint (counted once in `occ`).
    fp: Vec<CellIdx>,
    /// Deduplicated cells of the via footprint (counted once in `vocc`).
    vfp: Vec<CellIdx>,
    /// Cells (on every layer) where this net has a via.
    vias: Vec<CellIdx>,
    routed: bool,
    /// Current search-window margin (see [`RouteOptions::window_margin`]).
    margin: Option<u32>,
}

/// Congestion state + the effective costs written into `grid.cost` / `grid.via_penalty`.
#[derive(Clone)]
struct Congestion {
    base: Vec<u32>,
    history: Vec<f32>,
    occ: Vec<u16>,
    vocc: Vec<u16>,
    present: f32,
    bans: PadBans,
    /// Net being routed (its own pad bans are lifted), or `NO_OWNER`.
    cur: u32,
    /// Whether the net being routed is wide (wide bans apply).
    cur_wide: bool,
}

/// Per-cell pad keep-outs for vias and wide tracks: the net whose pad it is (only that
/// net may use the cell), [`MULTI`], or `NO_OWNER`.
#[derive(Clone)]
struct PadBans {
    via: Vec<u32>,
    /// Empty when no net is wider than the default track.
    wide: Vec<u32>,
    /// Cells where `via == net`, per net.
    own_via: HashMap<u32, Vec<CellIdx>>,
    /// Every cell with a wide ban.
    wide_cells: Vec<CellIdx>,
}

impl PadBans {
    fn new(grid: &RoutingGrid, board: &Board) -> Self {
        let r = &board.rules;
        let max_w = max_track_width(board);
        let mut via = vec![NO_OWNER; grid.len()];
        let mut wide = vec![NO_OWNER; if max_w > r.track_width { grid.len() } else { 0 }];
        let mark = |ban: &mut [u32], c: CellIdx, v: u32| {
            let b = &mut ban[c as usize];
            *b = if *b == NO_OWNER || *b == v { v } else { MULTI };
        };
        let plane = grid.nx * grid.ny;
        for pad in &board.pads {
            let v = pad.net.map_or(MULTI, |n| n.0);
            // TODO(phase 1): use max(pad, routing net) clearance, not only the pad's.
            let clr = pad.net.map_or(r.clearance, |n| board.clearance_of(n));
            // Through vias span every layer: a pad on any layer bans them on all.
            for c in grid.cells_near_pad(pad, clr + r.via_diameter / 2, 0) {
                for l in 0..grid.nl {
                    mark(&mut via, c + l * plane, v);
                }
            }
            if !wide.is_empty() {
                for &l in &pad.layers {
                    let keepout = grid.track_keepout(clr + max_w / 2);
                    for c in grid.cells_near_pad(pad, keepout, l.0 as u32) {
                        mark(&mut wide, c, v);
                    }
                }
            }
        }
        // Copper from before routing: the same, plus room between the drills of vias, also
        // of the same net.
        for s in existing_copper(board) {
            let clr = board.clearance_of(s.net);
            for (c, _) in grid.cells_near_stroke(&s, clr + r.via_diameter / 2, 0) {
                for l in 0..grid.nl {
                    mark(&mut via, c + l * plane, s.net.0);
                }
            }
            if s.drill > 0 {
                let d = (s.drill + r.via_drill) / 2 + r.hole_to_hole;
                for l in 0..grid.nl {
                    for c in grid.cells_within(s.a, d, l) {
                        via[c as usize] = MULTI;
                    }
                }
            }
            if !wide.is_empty() {
                for &l in &s.layers {
                    let keepout = grid.track_keepout(clr + max_w / 2);
                    for (c, _) in grid.cells_near_stroke(&s, keepout, l) {
                        mark(&mut wide, c, s.net.0);
                    }
                }
            }
        }
        for k in &board.keepouts {
            let layers = || (0..grid.nl).filter(|&l| k.on_layer(LayerId(l as u8)));
            // A through via is on every layer, so one layer of the area is enough.
            if k.vias && layers().next().is_some() {
                for c in grid.cells_near_keepout(k, r.clearance + r.via_diameter / 2, 0) {
                    for l in 0..grid.nl {
                        via[(c + l * plane) as usize] = MULTI;
                    }
                }
            }
            if k.tracks && !wide.is_empty() {
                let keepout = grid.track_keepout(r.clearance + max_w / 2);
                for l in layers() {
                    for c in grid.cells_near_keepout(k, keepout, l) {
                        wide[c as usize] = MULTI;
                    }
                }
            }
        }
        // Board edge: vias and wide tracks keep `edge_clearance` from it, for every net.
        let edge = grid.edge_distances(board);
        let via_edge = (r.edge_clearance + r.via_diameter / 2) as f64;
        let wide_edge = grid.track_keepout(r.edge_clearance + max_w / 2) as f64;
        for (i, &d) in edge.iter().enumerate() {
            for l in 0..grid.nl {
                let c = i as CellIdx + l * plane;
                if d < via_edge {
                    via[c as usize] = MULTI;
                }
                if !wide.is_empty() && d < wide_edge {
                    wide[c as usize] = MULTI;
                }
            }
        }
        let mut own_via: HashMap<u32, Vec<CellIdx>> = HashMap::new();
        for (c, &v) in via.iter().enumerate() {
            if v != NO_OWNER && v != MULTI {
                own_via.entry(v).or_default().push(c as CellIdx);
            }
        }
        let wide_cells = (0..wide.len() as CellIdx)
            .filter(|&c| wide[c as usize] != NO_OWNER)
            .collect();
        Self {
            via,
            wide,
            own_via,
            wide_cells,
        }
    }
}

impl Congestion {
    /// Lift `net`'s own pad bans (and apply wide bans if `wide`) for the next search.
    fn begin(&mut self, grid: &mut RoutingGrid, net: NetId, wide: bool) {
        (self.cur, self.cur_wide) = (net.0, wide && !self.bans.wide.is_empty());
        self.refresh_bans(grid, net.0, self.cur_wide);
    }

    fn end(&mut self, grid: &mut RoutingGrid) {
        let net = self.cur;
        let was_wide = self.cur_wide;
        (self.cur, self.cur_wide) = (NO_OWNER, false);
        self.refresh_bans(grid, net, was_wide);
    }

    /// Recompute the cells whose cost depends on `net`'s bans (and the wide bans).
    fn refresh_bans(&self, grid: &mut RoutingGrid, net: u32, wide: bool) {
        for &c in self.bans.own_via.get(&net).into_iter().flatten() {
            self.update(grid, c as usize);
        }
        if wide {
            for &c in &self.bans.wide_cells {
                self.update(grid, c as usize);
            }
        }
    }

    #[inline]
    fn banned(&self, ban: &[u32], c: usize) -> bool {
        let b = ban[c];
        b != NO_OWNER && b != self.cur
    }

    #[inline]
    fn update(&self, grid: &mut RoutingGrid, c: usize) {
        if self.base[c] == BLOCKED || (self.cur_wide && self.banned(&self.bans.wide, c)) {
            grid.cost[c] = BLOCKED;
            return;
        }
        let h = 1.0 + self.history[c];
        let v = SCALE * self.base[c] as f32 * h * (1.0 + self.present * self.occ[c] as f32);
        // Never below SCALE: `WaveRequest::min_step` (A*) relies on it.
        grid.cost[c] = v.clamp(SCALE, MAX_CELL_COST) as u32;
        let vp = SCALE * h * self.present * self.vocc[c] as f32;
        grid.via_penalty[c] = if self.banned(&self.bans.via, c) {
            INF
        } else {
            vp.min(MAX_CELL_COST) as u32
        };
    }

    fn refresh_all(&self, grid: &mut RoutingGrid) {
        for c in 0..grid.cost.len() {
            self.update(grid, c);
        }
    }

    fn add(&mut self, grid: &mut RoutingGrid, net: &NetState, delta: i32) {
        self.add_cells(grid, &net.fp, &net.vfp, delta);
    }

    fn add_cells(&mut self, grid: &mut RoutingGrid, fp: &[CellIdx], vfp: &[CellIdx], delta: i32) {
        for &c in fp {
            let c = c as usize;
            self.occ[c] = (self.occ[c] as i32 + delta).max(0) as u16;
            self.update(grid, c);
        }
        for &c in vfp {
            let c = c as usize;
            self.vocc[c] = (self.vocc[c] as i32 + delta).max(0) as u16;
            self.update(grid, c);
        }
    }
}

pub struct Router<S: WavefrontSolver> {
    pub solver: S,
    pub options: RouteOptions,
    /// Runs the nets of a PathFinder batch at once (same output as without; ADR-0006).
    /// Used with `batch > 1` and a solver that can [`WavefrontSolver::fork`].
    pub executor: Option<Arc<dyn Executor>>,
}

impl<S: WavefrontSolver> Router<S> {
    pub fn new(solver: S, options: RouteOptions) -> Self {
        Self {
            solver,
            options,
            executor: None,
        }
    }

    /// Route the nets of each batch in parallel on `executor` (ADR-0006).
    pub fn with_executor(mut self, executor: Arc<dyn Executor>) -> Self {
        self.executor = Some(executor);
        self
    }

    pub async fn route(&mut self, board: &Board) -> Result<RouteResult, RouteError> {
        let rules = &board.rules;
        let pitch = self
            .options
            .pitch
            .unwrap_or((rules.track_width + rules.clearance) / 2);
        let mut grid = RoutingGrid::from_board(board, pitch)?;
        // Preferred direction: even layers horizontal, odd layers vertical.
        let wrong = (self.options.wrong_way_cost * SCALE).round() as u32;
        for l in 0..grid.nl as usize {
            let (h, v) = if l % 2 == 0 { (0, wrong) } else { (wrong, 0) };
            (grid.dir_extra[2 * l], grid.dir_extra[2 * l + 1]) = (h, v);
        }
        if self.options.diagonal {
            // No corner cutting keeps a diagonal inside the square of four passable cells;
            // that square is clear of a pad's keep-out only if the keep-out disc is wider
            // than the square's diagonal (2d > p·√2): the pad's ring cannot hide inside it.
            let d_min = board
                .nets
                .iter()
                .map(|n| board.clearance_of(n.id))
                .fold(rules.clearance, Nm::min)
                + rules.track_width / 2;
            if (d_min as f64) * 2.0 > pitch as f64 * std::f64::consts::SQRT_2 {
                grid.diagonal = true;
                let extra = (self.options.diagonal_cost * SCALE).round() as u32;
                grid.diag_extra.iter_mut().for_each(|e| *e = extra);
            } else {
                tracing::warn!(
                    pitch,
                    d_min,
                    "grid pitch too coarse for 45° steps; disabled"
                );
            }
        }
        // Per 45° of turn, in grid cost units.
        grid.bend_cost = (self.options.bend_cost * SCALE / 2.0).round() as u32;
        info!(
            solver = self.solver.name(),
            nx = grid.nx,
            ny = grid.ny,
            nl = grid.nl,
            pitch,
            "routing grid built"
        );

        let mut order: Vec<NetId> = board.nets.iter().map(|n| n.id).collect();
        let seed = self.options.seed;
        order.sort_by_cached_key(|&n| {
            let hp = half_perimeter(board, n) as f64;
            if seed == 0 {
                return hp as i64;
            }
            (hp * (unit(seed, n.0 as u64) - 0.5).exp2()) as i64
        });
        let bans = PadBans::new(&grid, board);
        let mut terminals = terminals(&grid, board, &bans);
        let mut nets: Vec<NetState> = order
            .into_iter()
            .map(|id| NetState {
                id,
                terminals: terminals.remove(&id).unwrap_or_default(),
                paths: Vec::new(),
                fp: Vec::new(),
                vfp: Vec::new(),
                vias: Vec::new(),
                routed: false,
                margin: self.options.window_margin,
            })
            .filter(|n| n.terminals.len() >= 2)
            .collect();

        let mut cong = Congestion {
            base: grid.cost.clone(),
            history: vec![0.0; grid.len()],
            occ: vec![0; grid.len()],
            vocc: vec![0; grid.len()],
            present: self.options.present_factor,
            bans,
            cur: NO_OWNER,
            cur_wide: false,
        };
        cong.refresh_all(&mut grid);

        let mut out = RouteResult {
            grid_cells: grid.len() as u64,
            ..Default::default()
        };
        // Speculative workers (ADR-0006): own copies of grid costs and congestion.
        let threads = self.executor.as_ref().map_or(1, |e| e.threads());
        let mut workers: Vec<Worker> = Vec::new();
        if threads > 1 && self.options.batch > 1 && !self.solver.batched() {
            for _ in 0..threads {
                let Some(solver) = self.solver.fork() else {
                    workers.clear();
                    break;
                };
                workers.push(Worker {
                    grid: grid.clone(),
                    cong: cong.clone(),
                    solver,
                    applied: 0,
                    done: Vec::new(),
                });
            }
        }
        let mut conflicted: Vec<bool> = vec![true; nets.len()];
        // Pairs `(a, b)`, `a < b`, that conflicted with each other in the last iteration.
        let mut pairs: HashSet<(usize, usize)> = HashSet::new();
        for iter in 0..self.options.max_iterations {
            out.iterations = iter + 1;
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
            sync_workers(&mut workers, &grid, &cong);
            for chunk in batches(&grid, &nets, &todo, self.options.batch, apart) {
                let chunk = &chunk[..];
                out.batches += 1;
                if chunk.len() > 1 && !workers.is_empty() {
                    self.route_batch_parallel(
                        &mut grid,
                        board,
                        &mut nets,
                        &mut cong,
                        chunk,
                        &mut workers,
                        &mut log,
                        &mut out,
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
                // A batching solver (GPU) gets every net's next search at once; the old
                // copper stays in place meanwhile (see `route_lockstep`).
                let lockstep = self.solver.batched();
                let mut found = Vec::with_capacity(chunk.len());
                if lockstep {
                    found = self
                        .route_lockstep(&mut grid, board, &nets, &mut cong, chunk, &mut out)
                        .await?;
                }
                for &k in chunk.iter().filter(|_| !lockstep) {
                    let id = nets[k].id;
                    cong.add(&mut grid, &nets[k], -1);
                    let wide = board.track_width_of(id) > board.rules.track_width;
                    cong.begin(&mut grid, id, wide);
                    let paths = self
                        .route_net(
                            &grid,
                            id,
                            &nets[k].terminals,
                            Search {
                                via_cost: self.options.via_cost,
                                margin: nets[k].margin,
                                pathfinder: true,
                            },
                            &mut out,
                        )
                        .await;
                    cong.end(&mut grid);
                    if chunk.len() > 1 {
                        cong.add(&mut grid, &nets[k], 1);
                    }
                    found.push(paths?);
                }
                for (&k, paths) in chunk.iter().zip(found) {
                    if lockstep || chunk.len() > 1 {
                        cong.add(&mut grid, &nets[k], -1);
                    }
                    install(&mut grid, board, &mut cong, &mut nets[k], paths);
                }
                for ([ofp, ovfp], &k) in before.into_iter().zip(chunk) {
                    log.push([ofp, ovfp, nets[k].fp.clone(), nets[k].vfp.clone()]);
                }
            }

            // Conflicts. Own footprints always cover own centre line / vias, hence `> 1`.
            let mut hot: Vec<CellIdx> = Vec::new();
            conflicted.iter_mut().for_each(|c| *c = false);
            for net in &nets {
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
            pairs.clear();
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
            if let Some(step) = self.options.window_margin {
                for (net, _) in nets.iter_mut().zip(&conflicted).filter(|(_, c)| **c) {
                    let cap = self.options.window_max_margin.unwrap_or(u32::MAX);
                    net.margin = net.margin.map(|m| m.saturating_add(step.max(1)).min(cap));
                }
            }
            let n_conf = conflicted.iter().filter(|&&c| c).count();
            let n_fail = nets.iter().filter(|n| !n.routed).count();
            info!(
                iter,
                rerouted = todo.len(),
                conflicts = n_conf,
                unroutable = n_fail,
                expansions = out.expansions,
                "PathFinder iteration"
            );
            if n_conf == 0 {
                break;
            }
            for &c in &hot {
                cong.history[c as usize] += self.options.history_factor;
            }
            tracing::trace!(hot = hot.len(), "hot cells");
            cong.present *= self.options.present_growth;
            cong.refresh_all(&mut grid);
        }

        if conflicted.iter().all(|&c| !c) && nets.iter().all(|n| n.routed) {
            self.cleanup_vias(
                &mut grid,
                board,
                &mut nets,
                &mut cong,
                &mut workers,
                &mut out,
            )
            .await?;
        }

        for (k, net) in nets.iter().enumerate() {
            if net.routed && !conflicted[k] {
                for path in &net.paths {
                    emit_geometry(&grid, board, net.id, path, &mut out);
                }
                out.routed.push(net.id);
            } else {
                if conflicted[k] {
                    out.conflicts += 1;
                }
                debug!(net = ?net.id, routed = net.routed, "net failed");
                out.failed.push(net.id);
            }
        }
        let merged = crate::vias::merge_close_vias(board, &mut out.tracks, &mut out.vias);
        if merged > 0 {
            info!(merged, "close vias merged");
        }
        // Repeated while it gains: moved copper frees room for its neighbours.
        for pass in 0..if self.options.smooth { 4 } else { 0 } {
            let st = crate::smooth::smooth(board, &mut out.tracks, &out.vias);
            info!(
                pass,
                chains = st.chains,
                rewritten = st.rewritten,
                before_mm = sigil_core::to_mm(st.length_before),
                after_mm = sigil_core::to_mm(st.length_after),
                "smoothing"
            );
            if st.rewritten == 0 || st.length_before - st.length_after < sigil_core::mm(1.0) {
                break;
            }
        }
        info!(
            routed = out.routed.len(),
            failed = out.failed.len(),
            iterations = out.iterations,
            "routing done"
        );
        out.sweep = self.solver.sweep_stats();
        Ok(out)
    }

    /// Route one Jacobi batch (`chunk`, every net against the same snapshot minus its own
    /// copper) on `workers` in parallel and commit it in order (ADR-0006). Leaves `grid`,
    /// `cong` and `nets` exactly as the sequential batch loop does.
    #[allow(clippy::too_many_arguments)]
    fn route_batch_parallel(
        &self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        chunk: &[usize],
        workers: &mut [Worker],
        log: &mut Vec<[Vec<CellIdx>; 4]>,
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        let search = Search {
            via_cost: self.options.via_cost,
            margin: None,
            pathfinder: true,
        };
        let results = self.run_workers(board, nets, chunk, workers, log, search, true);
        for (i, spec) in results.into_iter().enumerate() {
            let k = chunk[i];
            out.expansions += spec.out.expansions;
            out.pf_searches += spec.out.pf_searches;
            out.pf_window_cells += spec.out.pf_window_cells;
            out.window_fallbacks += spec.out.window_fallbacks;
            out.parallel_nets += 1;
            let old = [
                std::mem::take(&mut nets[k].fp),
                std::mem::take(&mut nets[k].vfp),
            ];
            cong.add_cells(grid, &old[0], &old[1], -1);
            install(grid, board, cong, &mut nets[k], spec.paths?);
            let [ofp, ovfp] = old;
            log.push([ofp, ovfp, nets[k].fp.clone(), nets[k].vfp.clone()]);
        }
        Ok(())
    }

    /// Search every net of `chunk` on `workers` (each against its copy, brought up to
    /// `log`, minus the net's own copper); results in `chunk` order. With `own_margin`
    /// a net uses its PathFinder window margin instead of `search.margin`.
    #[allow(clippy::too_many_arguments)]
    fn run_workers(
        &self,
        board: &Board,
        nets: &[NetState],
        chunk: &[usize],
        workers: &mut [Worker],
        log: &[[Vec<CellIdx>; 4]],
        search: Search,
        own_margin: bool,
    ) -> Vec<Spec> {
        let exec = self
            .executor
            .clone()
            .expect("workers exist only with an executor");
        {
            let next = AtomicUsize::new(0);
            let (opts, next) = (&self.options, &next);
            let tasks: Vec<Box<dyn FnOnce() + Send + '_>> = workers
                .iter_mut()
                .take(chunk.len())
                .map(|w| {
                    Box::new(move || {
                        w.replay(log);
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(&k) = chunk.get(i) else { break };
                            let net = &nets[k];
                            let wide = board.track_width_of(net.id) > board.rules.track_width;
                            let mut search = search;
                            if own_margin {
                                search.margin = net.margin;
                            }
                            let spec = w.route(opts, net, wide, search);
                            w.done.push((i, spec));
                        }
                    }) as Box<dyn FnOnce() + Send + '_>
                })
                .collect();
            exec.run(tasks);
        }
        let mut results: Vec<(usize, Spec)> =
            workers.iter_mut().flat_map(|w| w.done.drain(..)).collect();
        results.sort_unstable_by_key(|r| r.0);
        results.into_iter().map(|(_, spec)| spec).collect()
    }

    /// Via clean-up on a converged, conflict-free routing (see
    /// [`RouteOptions::cleanup_passes`]). Every other net's copper is effectively fixed:
    /// `present` is raised so that entering a foreign footprint costs the cell cap.
    ///
    /// With batches (`batch > 1`, ADR-0006) the candidates of [`CLEANUP_GROUP`] nets are
    /// searched against the same state — on the workers in parallel, if any — and
    /// accepted one by one with the same checks against the state as it is then, so the
    /// result stays conflict-free and does not depend on the thread count.
    async fn cleanup_vias(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        workers: &mut [Worker],
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        if self.options.cleanup_passes == 0 {
            return Ok(());
        }
        // Centre-line and via cells per net count, to check the other direction of a
        // conflict: someone else's line (via) inside our new track (via) footprint.
        let mut lines = vec![0u16; grid.len()];
        let mut vias = vec![0u16; grid.len()];
        let count = |cnt: &mut [u16], cells: &mut dyn Iterator<Item = CellIdx>, d: i32| {
            let mut cells: Vec<CellIdx> = cells.collect();
            cells.sort_unstable();
            cells.dedup();
            for c in cells {
                cnt[c as usize] = (cnt[c as usize] as i32 + d) as u16;
            }
        };
        for n in nets.iter() {
            count(&mut lines, &mut n.paths.iter().flatten().copied(), 1);
            count(&mut vias, &mut n.vias.iter().copied(), 1);
        }
        cong.present = 1e6;
        cong.refresh_all(grid);
        sync_workers(workers, grid, cong);
        let mut log: Vec<[Vec<CellIdx>; 4]> = Vec::new();
        let via_cost = self.options.cleanup_via_cost;
        let search = Search {
            via_cost,
            margin: None,
            pathfinder: false,
        };
        for pass in 0..self.options.cleanup_passes {
            let mut order: Vec<usize> = (0..nets.len())
                .filter(|&k| self.options.cleanup_length || !nets[k].vias.is_empty())
                .collect();
            order.sort_by_key(|&k| std::cmp::Reverse(nets[k].vias.len()));
            let (mut saved, mut improved) = (0, 0);
            // With batches, candidates are searched in fixed groups against one state
            // (in parallel when there are workers): the same result for any thread count.
            let group = if self.options.batch > 1 {
                CLEANUP_GROUP
            } else {
                1
            };
            for chunk in order.chunks(group) {
                let mut pre: Vec<Option<Spec>> = if group == 1 {
                    vec![None]
                } else if !workers.is_empty() {
                    self.run_workers(board, nets, chunk, workers, &log, search, false)
                        .into_iter()
                        .map(Some)
                        .collect()
                } else {
                    let mut pre = Vec::with_capacity(chunk.len());
                    for &k in chunk {
                        let id = nets[k].id;
                        let wide = board.track_width_of(id) > board.rules.track_width;
                        cong.add(grid, &nets[k], -1);
                        cong.begin(grid, id, wide);
                        let mut o = RouteResult::default();
                        let paths = self
                            .route_net(grid, id, &nets[k].terminals, search, &mut o)
                            .await;
                        cong.end(grid);
                        cong.add(grid, &nets[k], 1);
                        pre.push(Some(Spec { paths, out: o }));
                    }
                    pre
                };
                for (&k, spec) in chunk.iter().zip(pre.iter_mut()) {
                    let old = [nets[k].fp.clone(), nets[k].vfp.clone()];
                    cong.add(grid, &nets[k], -1);
                    count(&mut lines, &mut nets[k].paths.iter().flatten().copied(), -1);
                    count(&mut vias, &mut nets[k].vias.iter().copied(), -1);
                    let id = nets[k].id;
                    let found = match spec.take() {
                        Some(spec) => {
                            out.expansions += spec.out.expansions;
                            spec.paths
                        }
                        None => {
                            let wide = board.track_width_of(id) > board.rules.track_width;
                            cong.begin(grid, id, wide);
                            let found = self
                                .route_net(grid, id, &nets[k].terminals, search, out)
                                .await;
                            cong.end(grid);
                            found
                        }
                    };
                    if let Some(paths) = found? {
                        let (fp, vfp, new_vias) = footprints(grid, board, id, &paths);
                        let (old_v, new_v) = (nets[k].vias.len(), new_vias.len());
                        let better = new_v < old_v
                            || (self.options.cleanup_length
                                && new_v == old_v
                                && path_length(grid, &paths) + 0.5
                                    < path_length(grid, &nets[k].paths));
                        let clean = better
                            && paths.iter().flatten().all(|&c| cong.occ[c as usize] == 0)
                            && new_vias.iter().all(|&c| cong.vocc[c as usize] == 0)
                            && fp.iter().all(|&c| lines[c as usize] == 0)
                            && vfp.iter().all(|&c| vias[c as usize] == 0);
                        if clean {
                            improved += 1;
                            saved += (nets[k].vias.len() - new_vias.len()) / grid.nl as usize;
                            let net = &mut nets[k];
                            (net.fp, net.vfp, net.vias, net.paths) = (fp, vfp, new_vias, paths);
                        }
                    }
                    cong.add(grid, &nets[k], 1);
                    count(&mut lines, &mut nets[k].paths.iter().flatten().copied(), 1);
                    count(&mut vias, &mut nets[k].vias.iter().copied(), 1);
                    if !workers.is_empty() && (old[0] != nets[k].fp || old[1] != nets[k].vfp) {
                        let [ofp, ovfp] = old;
                        log.push([ofp, ovfp, nets[k].fp.clone(), nets[k].vfp.clone()]);
                    }
                }
            }
            info!(
                pass,
                vias_removed = saved,
                nets_improved = improved,
                "via clean-up"
            );
            if improved == 0 {
                break;
            }
        }
        Ok(())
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
    fn wave_request(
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
    fn connection_request(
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

    /// Route the nets of one batch in lockstep (ADR-0002): every round hands the
    /// solver the next search of every unfinished net at once ([`WavefrontSolver::
    /// solve_batch`]) — with [`RouteOptions::connections`] every connection of every net,
    /// in a single round. Each net's problems are a snapshot of the board with only its
    /// *own* old copper removed and its own pad bans lifted — the same state the
    /// sequential batch loop gives it, so the result is identical to routing the batch
    /// one net at a time. The nets' old copper is still in `cong` on return.
    async fn route_lockstep(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &[NetState],
        cong: &mut Congestion,
        chunk: &[usize],
        out: &mut RouteResult,
    ) -> Result<Vec<Option<Vec<Vec<CellIdx>>>>, RouteError> {
        struct Run {
            tree: Vec<CellIdx>,
            /// Tree growth: unconnected terminals. Connections: empty.
            remaining: Vec<Vec<CellIdx>>,
            /// Connections not searched yet (only with `RouteOptions::connections`).
            conns: Vec<(usize, usize)>,
            paths: Vec<Vec<CellIdx>>,
            failed: bool,
        }
        let via_cost = self.options.via_cost;
        let connections = self.options.connections;
        let mut runs: Vec<Run> = chunk
            .iter()
            .map(|&k| {
                let t = &nets[k].terminals;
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
                    failed: false,
                }
            })
            .collect();
        // Problems of net `k` for `reqs`, on the board as net `k` sees it.
        let snapshot =
            |grid: &mut RoutingGrid, cong: &mut Congestion, k: usize, reqs: &[&WaveRequest]| {
                let net = &nets[k];
                cong.add(grid, net, -1);
                cong.begin(
                    grid,
                    net.id,
                    board.track_width_of(net.id) > board.rules.track_width,
                );
                let ps: Vec<WindowProblem> = reqs
                    .iter()
                    .map(|req| WindowProblem::extract(grid, req))
                    .collect();
                cong.end(grid);
                cong.add(grid, net, 1);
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
                if run.failed {
                    continue;
                }
                let k = chunk[j];
                let (id, margin, t) = (nets[k].id, nets[k].margin, &nets[k].terminals);
                let first = reqs.len();
                if connections {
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
                if run.failed {
                    continue;
                }
                if connections {
                    // Nearest cell of the far terminal; ties by cell index, as in `route_net`.
                    let Some(&target) = reqs[i]
                        .targets
                        .iter()
                        .min_by_key(|&&c| (dist_of(p, f, c), c))
                    else {
                        continue;
                    };
                    match p.local(target).filter(|&t| f[t as usize] != INF) {
                        Some(t) => run.paths.push(p.backtrace(f, t)),
                        None => run.failed = true,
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
                    run.failed = true;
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
            .map(|r| (!r.failed).then_some(r.paths))
            .collect())
    }
}

/// Replace `net`'s copper with `paths` (`None` = unrouted) and count the new footprints.
/// The old ones must already be removed from `cong`.
fn install(
    grid: &mut RoutingGrid,
    board: &Board,
    cong: &mut Congestion,
    net: &mut NetState,
    paths: Option<Vec<Vec<CellIdx>>>,
) {
    (net.fp, net.vfp, net.vias, net.paths, net.routed) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), false);
    if let Some(paths) = paths {
        let (fp, vfp, vias) = footprints(grid, board, net.id, &paths);
        (net.fp, net.vfp, net.vias, net.paths, net.routed) = (fp, vfp, vias, paths, true);
        cong.add(grid, net, 1);
    }
}

/// A parallel PathFinder worker (ADR-0006): its own copy of the grid costs and the
/// congestion state, brought up to date by replaying the iteration's committed changes.
struct Worker {
    grid: RoutingGrid,
    cong: Congestion,
    solver: Box<dyn SyncSolver>,
    /// Entries of the iteration's commit log already replayed.
    applied: usize,
    /// Results of the current batch: (position in the batch, result).
    done: Vec<(usize, Spec)>,
}

/// Copy the main state into every worker and reset their commit-log position.
fn sync_workers(workers: &mut [Worker], grid: &RoutingGrid, cong: &Congestion) {
    for w in workers {
        w.grid.cost.clone_from(&grid.cost);
        w.grid.via_penalty.clone_from(&grid.via_penalty);
        w.cong.history.clone_from(&cong.history);
        w.cong.occ.clone_from(&cong.occ);
        w.cong.vocc.clone_from(&cong.vocc);
        w.cong.present = cong.present;
        w.applied = 0;
    }
}

/// Result of one net's search on a worker, and its counters.
struct Spec {
    paths: Result<Option<Vec<Vec<CellIdx>>>, RouteError>,
    out: RouteResult,
}

impl Worker {
    /// Bring the copy up to the main state: apply commits it has not seen.
    fn replay(&mut self, log: &[[Vec<CellIdx>; 4]]) {
        for [ofp, ovfp, nfp, nvfp] in &log[self.applied..] {
            self.cong.add_cells(&mut self.grid, ofp, ovfp, -1);
            self.cong.add_cells(&mut self.grid, nfp, nvfp, 1);
        }
        self.applied = log.len();
    }

    /// Route `net` against the copy minus its own copper; the copy is restored after.
    fn route(&mut self, opts: &RouteOptions, net: &NetState, wide: bool, search: Search) -> Spec {
        self.cong.add(&mut self.grid, net, -1);
        self.cong.begin(&mut self.grid, net.id, wide);
        let mut router = Router {
            solver: Fork {
                inner: &mut *self.solver,
            },
            options: opts.clone(),
            executor: None,
        };
        let mut out = RouteResult::default();
        let paths =
            block_ready(router.route_net(&self.grid, net.id, &net.terminals, search, &mut out));
        self.cong.end(&mut self.grid);
        self.cong.add(&mut self.grid, net, 1);
        Spec { paths, out }
    }
}

/// What has to be connected, per net: groups of cells, one group per pad. Pads that
/// tracks and vias on `board` already join are one group, which also has the cells on that
/// copper where a new track can end: centre inside the copper (so the joint is a real
/// overlap, not a graze) and far enough from other nets.
fn terminals(
    grid: &RoutingGrid,
    board: &Board,
    bans: &PadBans,
) -> HashMap<NetId, Vec<Vec<CellIdx>>> {
    let groups = if board.tracks.is_empty() && board.vias.is_empty() {
        (0..board.pads.len()).collect()
    } else {
        sigil_core::drc::connected_groups(board)
    };
    let mut out: HashMap<NetId, Vec<Vec<CellIdx>>> = HashMap::new();
    // Group label → position in the net's list.
    let mut at: HashMap<usize, usize> = HashMap::new();
    for (pad, &g) in board.pads.iter().zip(&groups) {
        let Some(net) = pad.net else { continue };
        let list = out.entry(net).or_default();
        let k = *at.entry(g).or_insert(list.len());
        if k == list.len() {
            list.push(Vec::new());
        }
        list[k].extend(pad.layers.iter().map(|&l| grid.cell_of(pad.at, l)));
    }
    for (s, g) in existing_copper(board).zip(&groups[board.pads.len()..]) {
        // Copper that reaches no pad is only an obstacle.
        let Some(&k) = at.get(g) else { continue };
        let Some(list) = out.get_mut(&s.net) else {
            continue;
        };
        let wide = !bans.wide.is_empty() && board.track_width_of(s.net) > board.rules.track_width;
        list[k].extend(landing_cells(grid, &s).into_iter().filter(|&c| {
            grid.passable(c, s.net.0)
                && (!wide || [NO_OWNER, s.net.0].contains(&bans.wide[c as usize]))
        }));
    }
    for cells in out.values_mut().flatten() {
        let mut seen = HashSet::new();
        cells.retain(|&c| seen.insert(c));
    }
    out
}

/// Cells whose centre lies in the copper of `s`; for a via only the one at its centre.
fn landing_cells(grid: &RoutingGrid, s: &Stroke) -> Vec<CellIdx> {
    let mut cells = Vec::new();
    for &l in &s.layers {
        let inside = grid.cells_near_stroke(s, 1, l).map(|(c, _)| c);
        if s.drill > 0 {
            let centre = grid.cell_of(s.a, LayerId(l as u8));
            cells.extend(inside.filter(|&c| c == centre));
        } else {
            cells.extend(inside);
        }
    }
    cells
}

fn max_track_width(board: &Board) -> Nm {
    board
        .nets
        .iter()
        .map(|n| board.track_width_of(n.id))
        .fold(board.rules.track_width, Nm::max)
}

/// Inclusive cell box `(x0, y0, x1, y1)`.
type Win = crate::solver::CellBox;

/// How [`Router::route_net`] searches.
#[derive(Clone, Copy)]
struct Search {
    /// Layer-change cost in free cells.
    via_cost: u32,
    /// Search-window margin; `None` = whole grid.
    margin: Option<u32>,
    /// Counted in the PathFinder window statistics (not the via clean-up).
    pathfinder: bool,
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
fn spanning_tree(grid: &RoutingGrid, terminals: &[Vec<CellIdx>]) -> Vec<(usize, usize)> {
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

/// Pseudo-random number in `[0, 1)` from `(seed, key)` (SplitMix64): the same on every
/// platform, so a seed names one result.
fn unit(seed: u64, key: u64) -> f64 {
    let mut z = seed
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(key.wrapping_mul(0xBF58_476D_1CE4_E5B9));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (z >> 11) as f64 / (1u64 << 53) as f64
}

/// In-plane length of `paths` in cells (45° steps count √2).
fn path_length(grid: &RoutingGrid, paths: &[Vec<CellIdx>]) -> f64 {
    paths
        .iter()
        .flat_map(|p| p.windows(2))
        .map(|w| {
            let (a, b) = (grid.coords(w[0]), grid.coords(w[1]));
            match (a.0 != b.0, a.1 != b.1) {
                (true, true) => std::f64::consts::SQRT_2,
                (false, false) => 0.0,
                _ => 1.0,
            }
        })
        .sum()
}

fn half_perimeter(board: &Board, net: NetId) -> Nm {
    let (mut x0, mut y0, mut x1, mut y1) = (Nm::MAX, Nm::MAX, Nm::MIN, Nm::MIN);
    for p in board.pads_of(net) {
        x0 = x0.min(p.at.x);
        y0 = y0.min(p.at.y);
        x1 = x1.max(p.at.x);
        y1 = y1.max(p.at.y);
    }
    if x0 > x1 { 0 } else { (x1 - x0) + (y1 - y0) }
}

/// Walk downhill from `target` to a source. Prefers going straight to reduce bends.
pub fn backtrace(
    grid: &RoutingGrid,
    req: &WaveRequest,
    field: &DistanceField,
    target: CellIdx,
) -> Vec<CellIdx> {
    if !field.states.is_empty() {
        return backtrace_states(grid, req, field, target);
    }
    let mut path = vec![target];
    let mut cur = target;
    let mut last_delta: i64 = 0;
    while field.dist[cur as usize] != 0 {
        let d_cur = field.dist[cur as usize];
        let mut chosen = None;
        for (n, step) in neighbours(grid, cur) {
            let dn = field.dist[n as usize];
            if dn == INF {
                continue;
            }
            // Stepping n -> cur must explain d_cur exactly.
            let Some(c) = step_cost(grid, req, n, cur, step) else {
                continue;
            };
            if dn.checked_add(c) == Some(d_cur) {
                let delta = n as i64 - cur as i64;
                if chosen.is_none() || delta == last_delta {
                    chosen = Some((n, delta));
                }
            }
        }
        let Some((n, delta)) = chosen else {
            debug_assert!(false, "backtrace stuck at cell {cur}");
            break;
        };
        last_delta = delta;
        path.push(n);
        cur = n;
    }
    path.reverse();
    path
}

/// [`backtrace`] on (cell, direction) states (bend cost, ADR-0004): starts from the
/// target's cheapest state (ties: lowest slot) and walks to a source state. A state of
/// slot `s` is entered from a neighbour whose step has slot `s`; among the predecessor
/// states that explain its distance exactly, going straight (same slot) wins, then the
/// first neighbour and the lowest slot — deterministic, and the same on any exact field.
fn backtrace_states(
    grid: &RoutingGrid,
    req: &WaveRequest,
    field: &DistanceField,
    target: CellIdx,
) -> Vec<CellIdx> {
    let k = dir_states(grid);
    let at = |c: CellIdx, slot: u32| field.state(c * k + slot);
    let mut path = vec![target];
    let (mut cur, mut slot) = (target, 0);
    for s in 1..k {
        if at(target, s) < at(target, slot) {
            slot = s;
        }
    }
    while at(cur, slot) != 0 {
        let d_cur = at(cur, slot);
        let mut chosen = None;
        'search: for (n, step) in neighbours(grid, cur) {
            let dir = step_dir(grid, n, cur);
            // A via keeps the state's slot; an in-plane step sets it.
            let via = dir == NO_DIR;
            if !via && dir_slot(grid, dir) != slot {
                continue;
            }
            let Some(c) = step_cost(grid, req, n, cur, step) else {
                continue;
            };
            let others = (0..k).filter(|&s| s != slot && !via);
            let order = std::iter::once(slot).chain(others);
            for s in order {
                let dn = at(n, s);
                if dn == INF {
                    continue;
                }
                let Some(turn) = turn_cost(grid, s, dir) else {
                    continue;
                };
                if dn.checked_add(c).and_then(|v| v.checked_add(turn)) == Some(d_cur) {
                    chosen = Some((n, s));
                    break 'search;
                }
            }
        }
        let Some((n, s)) = chosen else {
            debug_assert!(false, "state backtrace stuck at cell {cur}");
            break;
        };
        path.push(n);
        (cur, slot) = (n, s);
    }
    path.reverse();
    path
}

/// `(track footprint, via footprint, via cells)` of a routed net; see the module docs.
/// Exact on the grid: a cell is in a footprint iff its centre is strictly closer than the
/// required centre-to-centre distance.
fn footprints(
    grid: &RoutingGrid,
    board: &Board,
    net: NetId,
    paths: &[Vec<CellIdx>],
) -> (Vec<CellIdx>, Vec<CellIdx>, Vec<CellIdx>) {
    let r = &board.rules;
    let (w, clr) = (board.track_width_of(net), board.clearance_of(net));
    // A thin net next to a wide one is caught by the wide net's footprint; two wide nets
    // only if the wide footprint assumes the widest neighbour.
    let other_w = if w > r.track_width {
        max_track_width(board)
    } else {
        r.track_width
    };
    // Centre-to-centre distances that must be kept.
    let track_track = w / 2 + clr + other_w / 2;
    let via_track = r.via_diameter / 2 + clr + other_w / 2; // our via ↔ their track
    let track_via = w / 2 + clr + r.via_diameter / 2; // our track ↔ their via
    let via_via = r.via_diameter + clr;

    // A 45° segment does not pass through cell centres: any point within `d` of it is
    // within `√(d² + (p·√2/2)²)` of one of its ends (median formula), so its ends get
    // footprints of that radius. Grid centres between `d` and that radius are rare (with
    // default rules there are none), so this costs little.
    let half_diag = grid.pitch as f64 / std::f64::consts::SQRT_2;
    let widen = |d: Nm| ((d as f64).hypot(half_diag)).ceil() as Nm;
    let (mut fp, mut vfp, mut vias) = (Vec::new(), Vec::new(), Vec::new());
    for path in paths {
        for (k, &c) in path.iter().enumerate() {
            let (p, l) = grid.center_of(c);
            let (x, y, _) = grid.coords(c);
            let diagonal_at = |o: Option<&CellIdx>| {
                o.is_some_and(|&o| {
                    let (ox, oy, ol) = grid.coords(o);
                    ol == l.0 as u32 && ox != x && oy != y
                })
            };
            let diag = diagonal_at(k.checked_sub(1).and_then(|j| path.get(j)))
                || diagonal_at(path.get(k + 1));
            let (tt, tv) = if diag {
                (widen(track_track), widen(track_via))
            } else {
                (track_track, track_via)
            };
            fp.extend(grid.cells_within(p, tt, l.0 as u32));
            for layer in 0..grid.nl {
                vfp.extend(grid.cells_within(p, tv, layer));
            }
        }
        for s in path.windows(2) {
            let (p, l0) = grid.center_of(s[0]);
            let (_, l1) = grid.center_of(s[1]);
            if l0 != l1 {
                // Another net's 45° segment near this via is caught by *its* widened via
                // footprint (`track_via` is the same distance), so ours stays exact.
                for layer in 0..grid.nl {
                    fp.extend(grid.cells_within(p, via_track, layer));
                    vfp.extend(grid.cells_within(p, via_via, layer));
                    vias.push(grid.idx(grid.coords(s[0]).0, grid.coords(s[0]).1, layer));
                }
            }
        }
    }
    for v in [&mut fp, &mut vfp, &mut vias] {
        v.sort_unstable();
        v.dedup();
    }
    (fp, vfp, vias)
}

/// Cells → straight track segments + vias.
fn emit_geometry(
    grid: &RoutingGrid,
    board: &Board,
    net: NetId,
    path: &[CellIdx],
    out: &mut RouteResult,
) {
    if path.len() < 2 {
        return;
    }
    let rules = &board.rules;
    let width = board.track_width_of(net);
    let first = LayerId(0);
    let last = LayerId((grid.nl - 1) as u8);
    let pts: Vec<(Point, LayerId)> = path.iter().map(|&c| grid.center_of(c)).collect();

    let mut seg_start = pts[0];
    for i in 1..pts.len() {
        let (prev, cur) = (pts[i - 1], pts[i]);
        if prev.1 != cur.1 {
            if seg_start.0 != prev.0 {
                out.tracks.push(Track {
                    start: seg_start.0,
                    end: prev.0,
                    width,
                    layer: prev.1,
                    net,
                });
            }
            if out
                .vias
                .last()
                .is_none_or(|v| v.at != prev.0 || v.net != net)
            {
                out.vias.push(Via {
                    at: prev.0,
                    diameter: rules.via_diameter,
                    drill: rules.via_drill,
                    from: first,
                    to: last,
                    net,
                });
            }
            seg_start = cur;
            continue;
        }
        let is_end = i == pts.len() - 1;
        let bends = !is_end && {
            let next = pts[i + 1];
            next.1 != cur.1 || direction(prev.0, cur.0) != direction(cur.0, next.0)
        };
        if is_end || bends {
            out.tracks.push(Track {
                start: seg_start.0,
                end: cur.0,
                width,
                layer: cur.1,
                net,
            });
            seg_start = cur;
        }
    }
}

fn direction(a: Point, b: Point) -> (i64, i64) {
    ((b.x - a.x).signum(), (b.y - a.y).signum())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CpuSolver;
    use sigil_core::{Net, Pad, PadShape, Rect, drc, mm};

    fn pad(x: f64, y: f64, net: u32, layer: u8) -> Pad {
        Pad {
            name: None,
            at: Point::new(mm(x), mm(y)),
            shape: PadShape::Rect {
                w: mm(1.0),
                h: mm(1.0),
            },
            layers: vec![LayerId(layer)],
            net: Some(NetId(net)),
        }
    }

    fn board(layers: u8) -> Board {
        Board::with_signal_layers(
            Rect::new(Point::new(0, 0), Point::new(mm(20.0), mm(20.0))),
            layers,
        )
    }

    /// Lockstep batches (a batching solver, here the CPU sweep reference) give exactly the
    /// routing of the one-net-at-a-time loop with A*, for every batching and window mode.
    #[test]
    fn lockstep_batches_match_sequential_routing() {
        let mut b = board(2);
        let mut seed = 0x0dd_ba11_u32;
        let mut rnd = move |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        b.nets = (1..=7)
            .map(|n| Net::new(NetId(n), format!("N{n}")))
            .collect();
        for n in 1..=7 {
            for _ in 0..2 + rnd(3) {
                let (x, y) = (1.5 + rnd(17) as f64, 1.5 + rnd(17) as f64);
                if b.pads
                    .iter()
                    .all(|p| (p.at.x - mm(x)).abs().max((p.at.y - mm(y)).abs()) > mm(1.6))
                {
                    b.pads.push(pad(x, y, n, rnd(2) as u8));
                }
            }
        }
        for (batch, overlap, margin, conn, connections, diagonal) in [
            (1, false, None, false, false, false),
            (4, false, None, false, false, false),
            (8, true, None, false, false, false),
            (8, true, Some(8), false, false, false),
            (8, true, Some(8), true, false, false),
            (1, false, None, false, true, false),
            (8, true, None, false, true, false),
            (8, true, Some(8), false, true, false),
            (1, false, None, false, false, true),
            (8, true, Some(8), true, false, true),
            (8, true, Some(8), false, true, true),
        ] {
            let options = RouteOptions {
                batch,
                batch_overlap: overlap,
                window_margin: margin,
                connection_window: conn,
                connections,
                diagonal,
                diagonal_cost: 1.0,
                ..Default::default()
            };
            let want =
                pollster::block_on(Router::new(CpuSolver::default(), options.clone()).route(&b))
                    .unwrap();
            let lockstep = crate::SweepSolver {
                batched: true,
                ..Default::default()
            };
            let got = pollster::block_on(Router::new(lockstep, options).route(&b)).unwrap();
            let what = format!(
                "batch {batch}, overlap {overlap}, margin {margin:?}, conn {conn}, \
                 connections {connections}, diagonal {diagonal}"
            );
            assert!(!want.routed.is_empty(), "{what}");
            assert_eq!(got.tracks, want.tracks, "{what}");
            assert_eq!(got.vias, want.vias, "{what}");
            assert_eq!(got.failed, want.failed, "{what}");
            assert_eq!(got.iterations, want.iterations, "{what}");
        }
    }

    /// Scoped threads, as the CLI runs them.
    struct Threads(usize);

    impl Executor for Threads {
        fn threads(&self) -> usize {
            self.0
        }

        fn run<'a>(&self, tasks: Vec<Box<dyn FnOnce() + Send + 'a>>) {
            std::thread::scope(|s| {
                for t in tasks {
                    s.spawn(t);
                }
            });
        }
    }

    /// Parallel batches (ADR-0006) give exactly the one-thread batch routing, for any
    /// number of workers and every search mode the CPU solver has, via clean-up
    /// included (grouped, so independent of the thread count), and stay DRC-clean.
    #[test]
    fn parallel_batches_match_sequential_batches() {
        let mut b = board(2);
        let mut seed = 0x5eed_1234_u32;
        let mut rnd = move |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        b.nets = (1..=14)
            .map(|n| Net::new(NetId(n), format!("N{n}")))
            .collect();
        for n in 1..=14 {
            for _ in 0..2 + rnd(3) {
                let (x, y) = (1.5 + rnd(17) as f64, 1.5 + rnd(17) as f64);
                if b.pads
                    .iter()
                    .all(|p| (p.at.x - mm(x)).abs().max((p.at.y - mm(y)).abs()) > mm(1.6))
                {
                    b.pads.push(pad(x, y, n, rnd(2) as u8));
                }
            }
        }
        for (batch, overlap, margin, connections, diagonal, bend_cost) in [
            (8, true, None, false, false, 0.0),
            (4, false, None, false, false, 0.0),
            (8, true, Some(6), false, false, 0.0),
            (8, true, None, true, false, 0.0),
            (8, true, None, false, true, 0.0),
            (8, true, None, false, false, 1.0),
        ] {
            let options = RouteOptions {
                batch,
                batch_overlap: overlap,
                window_margin: margin,
                connections,
                diagonal,
                diagonal_cost: 1.0,
                bend_cost,
                ..Default::default()
            };
            let want =
                pollster::block_on(Router::new(CpuSolver::default(), options.clone()).route(&b))
                    .unwrap();
            assert!(!want.routed.is_empty());
            assert_drc_clean(&b, &want);
            let executors: [Arc<dyn Executor>; 3] = [
                Arc::new(crate::parallel::Sequential(2)),
                Arc::new(crate::parallel::Sequential(5)),
                Arc::new(Threads(4)),
            ];
            for exec in executors {
                let n = exec.threads();
                let got = pollster::block_on(
                    Router::new(CpuSolver::default(), options.clone())
                        .with_executor(exec)
                        .route(&b),
                )
                .unwrap();
                let what = format!(
                    "{n} workers, batch {batch}, overlap {overlap}, margin {margin:?}, \
                     connections {connections}, diagonal {diagonal}, bend {bend_cost}"
                );
                assert!(got.parallel_nets > 0, "{what}");
                assert_eq!(got.tracks, want.tracks, "{what}");
                assert_eq!(got.vias, want.vias, "{what}");
                assert_eq!(got.failed, want.failed, "{what}");
                assert_eq!(got.iterations, want.iterations, "{what}");
            }
        }
    }

    #[test]
    fn spanning_tree_links_nearest_terminals() {
        let grid = RoutingGrid::from_board(&board(1), mm(0.5)).unwrap();
        let at = |x, y| vec![grid.idx(x, y, 0)];
        // A row 0-10-30 and a terminal above the middle one.
        let t = [at(0, 0), at(30, 0), at(10, 0), at(10, 5)];
        assert_eq!(spanning_tree(&grid, &t), vec![(0, 2), (2, 3), (2, 1)]);
        assert_eq!(spanning_tree(&grid, &t[..1]), vec![]);
    }

    /// Connection routing: a multi-pin net still comes out connected and DRC-clean.
    #[test]
    fn connection_routing_connects_every_pin() {
        let mut b = board(2);
        b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
        b.pads = vec![
            pad(2.0, 2.0, 1, 0),
            pad(18.0, 2.0, 1, 0),
            pad(10.0, 18.0, 1, 1),
            pad(2.0, 18.0, 1, 0),
            pad(2.0, 10.0, 2, 0),
            pad(18.0, 10.0, 2, 0),
        ];
        let options = RouteOptions {
            connections: true,
            ..Default::default()
        };
        let res = pollster::block_on(Router::new(CpuSolver::default(), options).route(&b)).unwrap();
        assert_eq!(res.failed, vec![]);
        assert_drc_clean(&b, &res);
    }

    #[test]
    fn routes_two_nets_on_two_layers() {
        let mut b = board(2);
        b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
        b.pads = vec![
            pad(2.0, 10.0, 1, 0),
            pad(18.0, 10.0, 1, 0),
            pad(10.0, 2.0, 2, 0),
            pad(10.0, 18.0, 2, 1),
        ];

        let mut router = Router::new(CpuSolver::default(), RouteOptions::default());
        let res = pollster::block_on(router.route(&b)).unwrap();
        assert_eq!(res.failed, vec![]);
        assert_eq!(res.routed.len(), 2);
        assert!(!res.tracks.is_empty());
        assert!(!res.vias.is_empty(), "net B must change layers");
        assert_drc_clean(&b, &res);
    }

    fn assert_drc_clean(board: &Board, res: &RouteResult) {
        let mut b = board.clone();
        res.apply(&mut b);
        let r = drc::check(&b);
        assert!(r.is_clean(), "{r:#?}");
    }

    fn route(b: &Board, options: RouteOptions) -> RouteResult {
        pollster::block_on(Router::new(CpuSolver::default(), options).route(b)).unwrap()
    }

    fn track(a: (f64, f64), b: (f64, f64), layer: u8, net: u32) -> Track {
        Track {
            start: Point::new(mm(a.0), mm(a.1)),
            end: Point::new(mm(b.0), mm(b.1)),
            width: mm(0.2),
            layer: LayerId(layer),
            net: NetId(net),
        }
    }

    fn keepout(x: (f64, f64), y: (f64, f64), layers: Vec<LayerId>) -> sigil_core::Keepout {
        let p = |x, y| Point::new(mm(x), mm(y));
        sigil_core::Keepout {
            outline: vec![p(x.0, y.0), p(x.1, y.0), p(x.1, y.1), p(x.0, y.1)],
            holes: vec![],
            grow: 0,
            layers,
            tracks: true,
            vias: true,
        }
    }

    /// A keep-out across the straight line of a default and a wide net: both go around, or
    /// under it where it is on one layer; the DRC sees it when they do not.
    #[test]
    fn routes_stay_out_of_keepouts() {
        let mut b = board(2);
        let mut wide = Net::new(NetId(1), "PWR");
        wide.track_width = Some(mm(0.6));
        b.nets = vec![wide, Net::new(NetId(2), "SIG")];
        b.pads = vec![
            pad(2.0, 9.0, 1, 0),
            pad(18.0, 9.0, 1, 0),
            pad(2.0, 11.0, 2, 0),
            pad(18.0, 11.0, 2, 0),
        ];
        let free = route(&b, RouteOptions::default());
        for layers in [vec![], vec![LayerId(0)]] {
            let one_layer = !layers.is_empty();
            let mut k = b.clone();
            // All but a gap at the bottom; on one layer, the full height of the board.
            let top = if one_layer { 20.0 } else { 16.0 };
            k.keepouts = vec![keepout((9.0, 11.0), (0.0, top), layers)];
            let res = route(&k, RouteOptions::default());
            assert_eq!(res.failed, vec![]);
            assert_drc_clean(&k, &res);
            assert_eq!(!res.vias.is_empty(), one_layer);

            free.apply(&mut k);
            let r = drc::check(&k);
            assert!(r.issues.iter().any(|i| i.kind == drc::IssueKind::Keepout));
            assert!(!r.is_clean());
        }
    }

    /// Areas closed only to vias or only to tracks let the other through.
    #[test]
    fn via_and_track_keepouts_are_separate() {
        let mut b = board(2);
        b.nets = vec![Net::new(NetId(1), "A")];
        b.pads = vec![pad(5.0, 10.0, 1, 0), pad(15.0, 10.0, 1, 1)];
        let mut k = keepout((0.0, 12.0), (0.0, 20.0), vec![LayerId(1)]);
        k.tracks = false;
        b.keepouts = vec![k];
        let res = route(&b, RouteOptions::default());
        assert_drc_clean(&b, &res);
        assert!(
            res.vias.iter().all(|v| v.at.x >= mm(12.5)),
            "{:?}",
            res.vias
        );

        (b.keepouts[0].tracks, b.keepouts[0].vias) = (true, false);
        b.keepouts[0].layers = vec![LayerId(0)];
        b.keepouts[0].outline = keepout((8.0, 20.0), (0.0, 20.0), vec![]).outline;
        let res = route(&b, RouteOptions::default());
        assert_drc_clean(&b, &res);
    }

    /// Copper from before routing: other nets go around it (by layer change here), its own
    /// net is completed from it and nothing is routed twice.
    #[test]
    fn existing_copper_is_kept_and_used() {
        let mut b = board(2);
        b.nets = (1..=3)
            .map(|n| Net::new(NetId(n), format!("N{n}")))
            .collect();
        b.pads = vec![
            // Fully routed already: a wall across the board.
            pad(10.0, 1.0, 1, 0),
            pad(10.0, 19.0, 1, 0),
            // Has to cross it.
            pad(3.0, 5.0, 2, 0),
            pad(17.0, 5.0, 2, 0),
            // Two of three pads joined, off the grid.
            pad(3.0, 12.0, 3, 0),
            pad(8.0, 12.0, 3, 0),
            pad(5.5, 17.0, 3, 0),
        ];
        b.tracks = vec![
            track((10.0, 1.0), (10.0, 19.0), 0, 1),
            track((3.0, 12.0), (5.0, 14.03), 0, 3),
            track((5.0, 14.03), (8.0, 12.0), 0, 3),
        ];
        for diagonal in [false, true] {
            let res = route(
                &b,
                RouteOptions {
                    diagonal,
                    ..Default::default()
                },
            );
            assert_eq!(res.routed, vec![NetId(3), NetId(2)]);
            assert_drc_clean(&b, &res);
            // From the existing corner, not from a pad: shorter than pad to pad (≥ 5.6 mm).
            let len: Vec<Track> = (res.tracks.iter())
                .filter(|t| t.net == NetId(3))
                .cloned()
                .collect();
            assert!(sigil_core::board::tracks_length(&len) < mm(4.0));
        }
        // Its own result is complete: routing again adds nothing.
        route(&b, RouteOptions::default()).apply(&mut b);
        let again = route(&b, RouteOptions::default());
        assert!(again.tracks.is_empty() && again.vias.is_empty() && again.failed.is_empty());
    }

    /// Rip out random pieces of a routed board and route again: still clean. Also with the
    /// batching solver.
    #[test]
    fn partly_routed_boards_come_out_clean() {
        let mut seed = 0x00c0_99e2_u32;
        let mut rnd = move |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        for _ in 0..6 {
            let mut b = board(2);
            b.nets = (1..=8)
                .map(|n| Net::new(NetId(n), format!("N{n}")))
                .collect();
            b.nets[0].track_width = Some(mm(0.4));
            for n in 1..=8 {
                for _ in 0..3 {
                    let (x, y) = (1.5 + rnd(17) as f64, 1.5 + rnd(17) as f64);
                    let far =
                        |p: &Pad| (p.at.x - mm(x)).abs().max((p.at.y - mm(y)).abs()) > mm(1.6);
                    if b.pads.iter().all(far) {
                        b.pads.push(pad(x, y, n, rnd(2) as u8));
                    }
                }
            }
            route(&b, RouteOptions::default()).apply(&mut b);
            assert!(drc::check(&b).is_clean());
            // Whole nets, so that no loose ends stay behind.
            let gone = [NetId(1 + rnd(8)), NetId(1 + rnd(8)), NetId(1)];
            b.tracks.retain(|t| !gone.contains(&t.net));
            b.vias.retain(|v| !gone.contains(&v.net));
            let res = route(&b, RouteOptions::default());
            assert_eq!(res.failed, vec![]);
            assert_drc_clean(&b, &res);
            let sweep = crate::SweepSolver {
                batched: true,
                ..Default::default()
            };
            let swept =
                pollster::block_on(Router::new(sweep, RouteOptions::default()).route(&b)).unwrap();
            assert_eq!((swept.tracks, swept.vias), (res.tracks, res.vias));
        }
    }

    /// The grid's pad rings are sized for default-width tracks and say nothing about vias.
    /// A wide net squeezed past round pads of another net, and a net that has to drop a
    /// via between pads, must still come out clean under the real-geometry DRC.
    #[test]
    fn wide_tracks_and_vias_keep_clear_of_pads() {
        let mut b = board(2);
        let mut wide = Net::new(NetId(1), "PWR");
        wide.track_width = Some(mm(0.6));
        b.nets = vec![wide, Net::new(NetId(2), "SIG"), Net::new(NetId(3), "X")];
        let round = |x: f64, y: f64, net: u32, layers: Vec<LayerId>| Pad {
            name: None,
            at: Point::new(mm(x), mm(y)),
            shape: PadShape::Circle { d: mm(1.6) },
            layers,
            net: Some(NetId(net)),
        };
        let both = || vec![LayerId(0), LayerId(1)];
        b.pads = vec![
            pad(2.0, 10.0, 1, 0),
            pad(18.0, 10.0, 1, 0),
            // A row of through-hole pads of net X across the wide net's straight line,
            // with gaps a 0.6 mm track fits through only with exact keep-outs.
            round(10.0, 6.0, 3, both()),
            round(10.0, 8.54, 3, both()),
            round(10.0, 11.08, 3, both()),
            round(10.0, 13.62, 3, both()),
            // SIG: from a top-layer pad to a bottom-layer pad on the other side of the row.
            pad(8.0, 2.0, 2, 0),
            pad(12.0, 2.0, 2, 1),
        ];
        // Also with 45° steps: diagonals must not cut past the pads' keep-outs.
        for (diagonal, diagonal_cost) in [(false, 0.0), (true, 0.0), (true, 1.0)] {
            let options = RouteOptions {
                diagonal,
                diagonal_cost,
                ..Default::default()
            };
            let res =
                pollster::block_on(Router::new(CpuSolver::default(), options).route(&b)).unwrap();
            assert_eq!(
                res.failed,
                vec![],
                "diagonal {diagonal}, iterations: {}",
                res.iterations
            );
            assert_drc_clean(&b, &res);
        }
    }

    /// 45° routing on a crowded random board: every net routed, real-geometry DRC clean,
    /// and some copper actually diagonal.
    #[test]
    fn diagonal_routing_is_drc_clean() {
        let mut b = board(2);
        let mut seed = 0x0d1a_60a1_u32;
        let mut rnd = move |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        b.nets = (1..=10)
            .map(|n| Net::new(NetId(n), format!("N{n}")))
            .collect();
        for n in 1..=10 {
            for _ in 0..2 + rnd(2) {
                let (x, y) = (1.5 + rnd(17) as f64, 1.5 + rnd(17) as f64);
                if b.pads
                    .iter()
                    .all(|p| (p.at.x - mm(x)).abs().max((p.at.y - mm(y)).abs()) > mm(1.6))
                {
                    b.pads.push(pad(x, y, n, rnd(2) as u8));
                }
            }
        }
        let options = RouteOptions {
            diagonal: true,
            ..Default::default()
        };
        let res = pollster::block_on(Router::new(CpuSolver::default(), options).route(&b)).unwrap();
        assert_eq!(res.failed, vec![], "iterations: {}", res.iterations);
        assert!(
            res.tracks
                .iter()
                .any(|t| t.start.x != t.end.x && t.start.y != t.end.y),
            "no diagonal track"
        );
        assert_drc_clean(&b, &res);
    }

    /// Bend cost (ADR-0004), with and without 45° steps: routes everything DRC-clean;
    /// the sweep solver refuses it. (Fewer bends: `cpu::tests`; on a board this small
    /// the plain search's straight-first backtrace is already near the minimum.)
    #[test]
    fn bend_cost_routing_is_drc_clean() {
        let mut b = board(2);
        let mut seed = 0x0bed_c057_u32;
        let mut rnd = move |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        b.nets = (1..=10)
            .map(|n| Net::new(NetId(n), format!("N{n}")))
            .collect();
        for n in 1..=10 {
            for _ in 0..2 + rnd(2) {
                let (x, y) = (1.5 + rnd(17) as f64, 1.5 + rnd(17) as f64);
                if b.pads
                    .iter()
                    .all(|p| (p.at.x - mm(x)).abs().max((p.at.y - mm(y)).abs()) > mm(1.6))
                {
                    b.pads.push(pad(x, y, n, rnd(2) as u8));
                }
            }
        }
        for diagonal in [false, true] {
            let options = RouteOptions {
                diagonal,
                bend_cost: 2.0,
                ..Default::default()
            };
            let res =
                pollster::block_on(Router::new(CpuSolver::default(), options).route(&b)).unwrap();
            assert_eq!(res.failed, vec![], "diagonal {diagonal}");
            assert_drc_clean(&b, &res);
        }
        let options = RouteOptions {
            bend_cost: 1.0,
            ..Default::default()
        };
        let sweep = crate::SweepSolver::default();
        assert!(pollster::block_on(Router::new(sweep, options).route(&b)).is_err());
    }

    /// Single layer, two nets whose straight lines cross, but there is room to detour:
    /// negotiation must push one around the other instead of failing.
    #[test]
    fn negotiation_resolves_a_crossing_with_a_detour() {
        let mut b = board(1);
        b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
        // A: left→right through the middle. B: from just above the middle to the bottom-right,
        // so B's shortest path would cut through A.
        b.pads = vec![
            pad(2.0, 10.0, 1, 0),
            pad(18.0, 10.0, 1, 0),
            pad(6.0, 6.0, 2, 0),
            pad(6.0, 14.0, 2, 0),
        ];
        // B can go around A's left pad; both nets must end up routed and conflict-free:
        // sequentially, in batches (ADR-0002), and on the sweep solver.
        let run = |batch, sweep: bool, window_margin, connection_window| {
            let options = RouteOptions {
                batch,
                window_margin,
                connection_window,
                // `connection_window` doubles as "route by connections" here: both are
                // per-connection windows, and the detour must work in either mode.
                connections: connection_window,
                ..Default::default()
            };
            if sweep {
                pollster::block_on(Router::new(crate::SweepSolver::default(), options).route(&b))
            } else {
                pollster::block_on(Router::new(CpuSolver::default(), options).route(&b))
            }
            .unwrap()
        };
        let reference = run(1, false, None, false);
        // The detour leaves a 10-cell window: it must grow while B stays in conflict.
        for (batch, sweep, window, conn) in [
            (1, false, None, false),
            (2, false, None, false),
            (2, true, None, false),
            (1, false, Some(10), false),
            (2, true, Some(10), false),
            (1, false, Some(10), true),
            (2, true, Some(10), true),
        ] {
            let res = run(batch, sweep, window, conn);
            assert_eq!(
                res.failed,
                vec![],
                "batch {batch}, sweep {sweep}, window {window:?} ({conn}), iterations: {}",
                res.iterations
            );
            assert_eq!(res.routed.len(), 2);
            assert_drc_clean(&b, &res);
            // Exact full-field sweeps reproduce the reference routing.
            if sweep && window.is_none() {
                assert_eq!(res.tracks, reference.tracks);
            }
        }
    }
}
