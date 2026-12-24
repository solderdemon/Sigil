//! Congestion state of the negotiation and the pad keep-outs that depend on who is
//! routing; both end up as effective costs in the grid.

use std::{collections::HashMap, sync::Arc};

use sigil_core::{Board, Fill, LayerId, NetId, Nm, Pad, ViaSize, plane::MIN_FILL_WIDTH};

use super::{
    SCALE,
    nets::{NetState, least_via},
    options::RouteOptions,
};
use crate::{
    CellDelta, CellIdx, RoutingGrid,
    grid::{BLOCKED, NO_OWNER, existing_copper},
    next_grid_epoch,
    solver::INF,
};

/// Per-cell cost cap: keeps path sums far from `u32::MAX` (paths of up to ~4000 cells).
const MAX_CELL_COST: f32 = 1_000_000.0;

/// Pad keep-out shared by pads of several nets (or a net-less pad): banned for everyone.
pub(super) const MULTI: u32 = u32::MAX - 1;

/// Tracks cells modified through [`Congestion::update`] since [`Congestion::begin_delta`],
/// so a batching solver uploads only sparse [`CellDelta`]s instead of scanning the grid.
#[derive(Default)]
struct DeltaLog {
    recording: bool,
    stamp: u32,
    seen: Vec<u32>,
    cells: Vec<CellIdx>,
}

impl Clone for DeltaLog {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Congestion state + the effective costs written into `grid.cost` / `grid.via_penalty`.
#[derive(Clone)]
pub(super) struct Congestion {
    pub(super) owner_epoch: u64,
    pub(super) base: Vec<u32>,
    pub(super) history: Vec<f32>,
    pub(super) occ: Vec<u16>,
    pub(super) vocc: Vec<u16>,
    pub(super) present: f32,
    /// Other nets' footprints are walls instead of costs.
    pub(super) hard: bool,
    pub(super) bans: Arc<PadBans>,
    /// Net being routed (its own pad bans are lifted), or `NO_OWNER`.
    cur: u32,
    /// [`Self::put_back`] leaves the bans as they are for the net, and the next
    /// [`Self::lift`] changes only what is different for its net: mostly little, while a
    /// class has bans all over the board. Between the two the costs are not those for
    /// nobody then ([`Self::settle`]).
    pub(super) keep_bans: bool,
    /// The bans of the rule class of the net being routed, per cell; all `NO_OWNER` in
    /// between. Empty when no net has a class.
    cur_track: Vec<u32>,
    cur_via: Vec<u32>,
    delta: DeltaLog,
}

/// Per-cell keep-outs that depend on who is routing: the net whose pad it is (only that
/// net may use the cell), [`MULTI`], or `NO_OWNER`.
pub(super) struct PadBans {
    /// For the vias of every net: the smallest via, the clearance of the pad's net.
    via: Vec<u32>,
    /// Nets that need more room than the grid and `via` give them.
    classes: Vec<RuleClass>,
    /// Net id → index into `classes`.
    class_of: HashMap<u32, usize>,
    /// Extra cost of a via in a small SMD pad (`RouteOptions::via_in_pad_cost`) or at a
    /// thermal spoke (`RouteOptions::via_at_spoke_cost`); empty when there are neither.
    via_extra: Vec<u32>,
    /// Cells where `via == net`, per net.
    own_via: HashMap<u32, Vec<CellIdx>>,
}

/// The bans of all nets with the same track width, clearance and via, on top of what holds for
/// every net: between two nets the larger clearance counts, and a wide track or a big via
/// needs more room. Cells ascending, only those where the class changes anything.
struct RuleClass {
    width: Nm,
    clearance: Nm,
    size: ViaSize,
    track: Vec<(CellIdx, u32)>,
    via: Vec<(CellIdx, u32)>,
    /// The cells of `track` and `via` that are banned for all but one net, per net.
    own: HashMap<u32, Vec<CellIdx>>,
}

/// Is a cell with this ban closed to `net`?
#[inline]
fn closed(ban: u32, net: u32) -> bool {
    ban != NO_OWNER && ban != net
}

fn mark(ban: &mut [u32], c: CellIdx, v: u32) {
    let b = &mut ban[c as usize];
    *b = if *b == NO_OWNER || *b == v { v } else { MULTI };
}

/// Cells where a via of `size` of a net with `clearance` is too close to a pad, to copper or
/// a hole from before routing, to a keep-out or to the board edge, into `via`.
fn via_bans(
    grid: &RoutingGrid,
    board: &Board,
    (size, clearance): (ViaSize, Nm),
    edge: &[f64],
    via: &mut [u32],
) {
    let r = &board.rules;
    let plane = grid.nx * grid.ny;
    // Through vias span every layer: a pad on any layer bans them on all.
    let mut all_layers =
        |c: CellIdx, v: u32| (0..grid.nl).for_each(|l| mark(via, c + l * plane, v));
    for pad in &board.pads {
        let v = pad.net.map_or(MULTI, |n| n.0);
        let clr = pad_clearance(board, pad).max(clearance);
        for c in grid.cells_near_pad(pad, clr + size.diameter / 2, 0) {
            all_layers(c, v);
        }
    }
    for s in existing_copper(board) {
        let clr = board.clearance_of(s.net).max(clearance);
        for (c, _) in grid.cells_near_stroke(&s, clr + size.diameter / 2, 0) {
            all_layers(c, s.net.0);
        }
    }
    // Room between the drills of vias, also of the same net.
    for s in existing_copper(board).filter(|s| s.drill > 0) {
        let d = (s.drill + size.drill) / 2 + r.hole_to_hole;
        for l in 0..grid.nl {
            for c in grid.cells_within(s.a, d, l) {
                via[c as usize] = MULTI;
            }
        }
    }
    // The same for the holes of through-hole pads. Other nets keep off the copper, which
    // is farther; a via of the pad's own net is of no use there, the pad is on every
    // layer. Where the input gives the pad's drill (`.kicad_pcb`), the hole is exact;
    // a DSN does not say, so then it is at most the pad without its ring.
    let hole_gap = r.hole_to_hole + size.drill / 2 - r.min_annular_ring;
    let through = |p: &&Pad| grid.nl > 1 && p.layers.len() == grid.nl as usize;
    for pad in board.pads.iter().filter(through) {
        // Strictly closer than 1 nm: on the copper itself.
        let near_copper = if pad.drill.is_some() {
            1
        } else {
            hole_gap.max(1)
        };
        for c in grid.cells_near_pad(pad, near_copper, 0) {
            for l in 0..grid.nl {
                via[(c + l * plane) as usize] = MULTI;
            }
        }
        if let Some(reach) = pad.hole_reach(size.drill, r.hole_to_hole) {
            for c in grid.cells_within(pad.at, reach, 0) {
                for l in 0..grid.nl {
                    via[(c + l * plane) as usize] = MULTI;
                }
            }
        }
    }
    for k in &board.keepouts {
        // A through via is on every layer, so one layer of the area is enough.
        if k.vias && (0..grid.nl).any(|l| k.on_layer(LayerId(l as u8))) {
            for c in grid.cells_near_keepout(k, k.clearance(r) + size.diameter / 2, 0) {
                for l in 0..grid.nl {
                    via[(c + l * plane) as usize] = MULTI;
                }
            }
        }
    }
    // Board edge: vias keep `edge_clearance` from it, for every net.
    let via_edge = (r.edge_clearance + size.diameter / 2) as f64;
    for (i, _) in edge.iter().enumerate().filter(|&(_, &d)| d < via_edge) {
        for l in 0..grid.nl {
            via[(i as CellIdx + l * plane) as usize] = MULTI;
        }
    }
}

/// Cells where a track `width` wide of a net with `clearance` is too close to a pad, to
/// copper from before routing, to a keep-out or to the board edge, into `track`.
fn track_bans(
    grid: &RoutingGrid,
    board: &Board,
    (width, clearance): (Nm, Nm),
    edge: &[f64],
    track: &mut [u32],
) {
    let r = &board.rules;
    let plane = grid.nx * grid.ny;
    for pad in &board.pads {
        let v = pad.net.map_or(MULTI, |n| n.0);
        let clr = pad_clearance(board, pad).max(clearance);
        let keepout = grid.track_keepout(clr + width / 2);
        for &l in &pad.layers {
            for c in grid.cells_near_pad(pad, keepout, l.0 as u32) {
                mark(track, c, v);
            }
        }
    }
    for s in existing_copper(board) {
        let clr = board.clearance_of(s.net).max(clearance);
        let keepout = grid.track_keepout(clr + width / 2);
        for &l in &s.layers {
            for (c, _) in grid.cells_near_stroke(&s, keepout, l) {
                mark(track, c, s.net.0);
            }
        }
    }
    for k in board.keepouts.iter().filter(|k| k.tracks) {
        let keepout = grid.track_keepout(k.clearance(r) + width / 2);
        for l in (0..grid.nl).filter(|&l| k.on_layer(LayerId(l as u8))) {
            for c in grid.cells_near_keepout(k, keepout, l) {
                track[c as usize] = MULTI;
            }
        }
    }
    let margin = grid.track_keepout(r.edge_clearance + width / 2) as f64;
    for (i, _) in edge.iter().enumerate().filter(|&(_, &d)| d < margin) {
        for l in 0..grid.nl {
            track[(i as CellIdx + l * plane) as usize] = MULTI;
        }
    }
}

fn pad_clearance(board: &Board, pad: &Pad) -> Nm {
    pad.net
        .map_or(board.rules.clearance, |n| board.clearance_of(n))
}

fn open_in(bans: &[(CellIdx, u32)], net: NetId, c: CellIdx) -> bool {
    let at = bans.binary_search_by_key(&c, |b| b.0);
    at.map_or(true, |i| !closed(bans[i].1, net.0))
}

impl PadBans {
    pub(super) fn new(
        grid: &RoutingGrid,
        board: &Board,
        options: &RouteOptions,
        fills: &[Fill],
    ) -> Self {
        let r = &board.rules;
        let plane = grid.nx * grid.ny;
        let mut via = vec![NO_OWNER; grid.len()];
        let edge = grid.edge_distances(board);
        let least_via = least_via(board);
        via_bans(grid, board, (least_via, 0), &edge, &mut via);
        // Big pads (thermal pads, tabs) have room for a via.
        // Only vias of the pad's own net get there.
        let own = |p: &Pad| p.net.map_or(r.via(), |n| board.via_of(n)).diameter;
        let small = |p: &&Pad| {
            let b = p.shape.bbox(p.at);
            p.layers.len() == 1 && 2 * b.width().min(b.height()) < 5 * own(p)
        };
        let mut via_extra = Vec::new();
        for pad in board.pads.iter().filter(small) {
            via_extra.resize(grid.len(), 0);
            for c in grid.cells_near_pad(pad, own(pad) / 2, 0) {
                for l in 0..grid.nl {
                    via_extra[(c + l * plane) as usize] = options.via_in_pad_cost * SCALE as u32;
                }
            }
        }
        let hole = r.via_diameter / 2 + r.plane_clearance + MIN_FILL_WIDTH / 2;
        for fill in fills {
            for pad in &board.pads {
                if pad.net != Some(fill.net) || !pad.layers.contains(&fill.layer) {
                    continue;
                }
                via_extra.resize(grid.len(), 0);
                for (_, end) in fill.spokes(pad, r.thermal_gap) {
                    for c in grid.cells_within(end, hole, 0) {
                        for l in 0..grid.nl {
                            let e = &mut via_extra[(c + l * plane) as usize];
                            *e = (*e).max(options.via_at_spoke_cost * SCALE as u32);
                        }
                    }
                }
            }
        }
        let mut own_via: HashMap<u32, Vec<CellIdx>> = HashMap::new();
        for (c, &v) in via.iter().enumerate() {
            if v != NO_OWNER && v != MULTI {
                own_via.entry(v).or_default().push(c as CellIdx);
            }
        }
        // The grid and `via` keep the clearance of the obstacle's net, for the default
        // width. That is enough for a net unless it is wider or asks for more clearance
        // than some obstacle. `via` is for the smallest via of all nets.
        let least = (board.pads.iter().map(|p| pad_clearance(board, p)))
            .chain(existing_copper(board).map(|s| board.clearance_of(s.net)))
            .fold(r.clearance, Nm::min);
        let mut classes: Vec<RuleClass> = Vec::new();
        let mut class_of = HashMap::new();
        for net in &board.nets {
            let (width, clearance) = (board.track_width_of(net.id), board.clearance_of(net.id));
            let size = board.via_of(net.id);
            let more_via = clearance > least || size != least_via;
            if width <= r.track_width && !more_via {
                continue;
            }
            let same = |c: &RuleClass| (c.width, c.clearance, c.size) == (width, clearance, size);
            let k = classes.iter().position(same).unwrap_or_else(|| {
                let mut ban = vec![NO_OWNER; grid.len()];
                track_bans(grid, board, (width, clearance), &edge, &mut ban);
                // Not where the grid says the same already.
                let track = (0..).zip(ban.iter().copied());
                let track = track.filter(|&(c, v)| {
                    let c = c as usize;
                    v != NO_OWNER && grid.cost[c] != BLOCKED && grid.owner[c] != v
                });
                let track = track.collect();
                let mut more = Vec::new();
                if more_via {
                    ban.fill(NO_OWNER);
                    via_bans(grid, board, (size, clearance), &edge, &mut ban);
                    let cells = (0..).zip(ban.iter().copied().zip(via.iter().copied()));
                    more = cells
                        .filter(|&(_, (v, base))| v != NO_OWNER && v != base && base != MULTI)
                        .map(|(c, (v, _))| (c, v))
                        .collect();
                }
                let track: Vec<(CellIdx, u32)> = track;
                let mut own: HashMap<u32, Vec<CellIdx>> = HashMap::new();
                for &(c, v) in track.iter().chain(&more).filter(|b| b.1 != MULTI) {
                    own.entry(v).or_default().push(c);
                }
                classes.push(RuleClass {
                    width,
                    clearance,
                    size,
                    track,
                    via: more,
                    own,
                });
                classes.len() - 1
            });
            class_of.insert(net.id.0, k);
        }
        Self {
            via,
            classes,
            class_of,
            via_extra,
            own_via,
        }
    }

    fn class(&self, net: u32) -> Option<&RuleClass> {
        self.class_of.get(&net).map(|&k| &self.classes[k])
    }

    /// May the centre line of `net` be in `c`, as far as the bans go?
    pub(super) fn track_ok(&self, net: NetId, c: CellIdx) -> bool {
        self.class(net.0).is_none_or(|k| open_in(&k.track, net, c))
    }

    /// May `net` have a via in `c`, as far as the bans go?
    pub(super) fn via_ok(&self, net: NetId, c: CellIdx) -> bool {
        !closed(self.via[c as usize], net.0)
            && self.class(net.0).is_none_or(|k| open_in(&k.via, net, c))
    }
}

impl Congestion {
    /// No copper yet; writes the initial effective costs into `grid`, whose `cost` so far
    /// is the base cost.
    pub(super) fn new(grid: &mut RoutingGrid, bans: PadBans, present: f32) -> Self {
        let dense = if bans.classes.is_empty() {
            0
        } else {
            grid.len()
        };
        let mut cong = Self {
            owner_epoch: next_grid_epoch(),
            base: grid.cost.clone(),
            history: vec![0.0; grid.len()],
            occ: vec![0; grid.len()],
            vocc: vec![0; grid.len()],
            present,
            hard: false,
            bans: Arc::new(bans),
            cur: NO_OWNER,
            keep_bans: false,
            cur_track: vec![NO_OWNER; dense],
            cur_via: vec![NO_OWNER; dense],
            delta: DeltaLog::default(),
        };
        cong.refresh_all(grid);
        cong
    }

    /// Show the board as `net` sees it: without its own copper, its own pad bans lifted
    /// and the bans of its rule class in force. Undone by [`Self::put_back`]; between the
    /// two, only read.
    pub(super) fn lift(&mut self, grid: &mut RoutingGrid, net: &NetState) {
        self.add(grid, net, -1);
        let (last, new) = (std::mem::replace(&mut self.cur, net.id.0), net.id.0);
        if last == NO_OWNER {
            self.refresh_bans(grid, new, true);
        } else if last != new {
            self.swap_bans(grid, last, new);
        }
    }

    /// Undo [`Self::lift`] of `net`.
    pub(super) fn put_back(&mut self, grid: &mut RoutingGrid, net: &NetState) {
        debug_assert_eq!(self.cur, net.id.0, "put back a net that was not lifted");
        if !self.keep_bans {
            self.settle(grid);
        }
        self.add(grid, net, 1);
    }

    /// The costs as they are for nobody, also with [`Self::keep_bans`].
    pub(super) fn settle(&mut self, grid: &mut RoutingGrid) {
        let last = std::mem::replace(&mut self.cur, NO_OWNER);
        if last != NO_OWNER {
            self.refresh_bans(grid, last, false);
        }
    }

    /// From the bans for `last` to those for `new`; `cur` is `new` already.
    fn swap_bans(&mut self, grid: &mut RoutingGrid, last: u32, new: u32) {
        let bans = self.bans.clone();
        if bans.class_of.get(&last) != bans.class_of.get(&new) {
            self.cur = NO_OWNER;
            self.refresh_bans(grid, last, false);
            self.cur = new;
            self.refresh_bans(grid, new, true);
            return;
        }
        let own = bans.class(new).map(|k| &k.own);
        for net in [last, new] {
            let class = own.and_then(|o| o.get(&net)).into_iter().flatten();
            for &c in class.chain(bans.own_via.get(&net).into_iter().flatten()) {
                self.update(grid, c as usize);
            }
        }
    }

    /// Put the bans of `net`'s rule class in force (or out of it) and recompute the cells
    /// whose cost depends on them or on `net`'s own bans.
    fn refresh_bans(&mut self, grid: &mut RoutingGrid, net: u32, on: bool) {
        let bans = self.bans.clone();
        if let Some(class) = bans.class(net) {
            for &(c, v) in &class.track {
                self.cur_track[c as usize] = if on { v } else { NO_OWNER };
            }
            for &(c, v) in &class.via {
                self.cur_via[c as usize] = if on { v } else { NO_OWNER };
            }
            for &(c, _) in class.track.iter().chain(&class.via) {
                self.update(grid, c as usize);
            }
        }
        for &c in bans.own_via.get(&net).into_iter().flatten() {
            self.update(grid, c as usize);
        }
    }

    /// Start recording every cell modified by [`Self::update`] relative to the current
    /// `grid` state.
    pub(super) fn begin_delta(&mut self, grid_len: usize) {
        if self.delta.seen.len() != grid_len {
            self.delta.seen.clear();
            self.delta.seen.resize(grid_len, 0);
            self.delta.stamp = 0;
        }
        self.delta.stamp = self.delta.stamp.wrapping_add(1);
        if self.delta.stamp == 0 {
            self.delta.seen.fill(0);
            self.delta.stamp = 1;
        }
        self.delta.cells.clear();
        self.delta.recording = true;
    }

    /// Snapshot the current `(cell, cost, via_penalty)` values of all cells modified
    /// since [`Self::begin_delta`], keeping recording active for further edits.
    pub(super) fn current_deltas(&self, grid: &RoutingGrid) -> Vec<CellDelta> {
        self.delta
            .cells
            .iter()
            .map(|&c| CellDelta {
                cell: c,
                cost: grid.cost[c as usize],
                via_penalty: grid.via_penalty[c as usize],
            })
            .collect()
    }

    /// Stop recording cell modifications.
    pub(super) fn end_delta(&mut self) {
        self.delta.recording = false;
        self.delta.cells.clear();
    }

    pub(super) fn is_recording_delta(&self) -> bool {
        self.delta.recording
    }

    #[inline]
    fn log(&mut self, c: usize) {
        if self.delta.recording && self.delta.seen[c] != self.delta.stamp {
            self.delta.seen[c] = self.delta.stamp;
            self.delta.cells.push(c as CellIdx);
        }
    }

    #[inline]
    fn update(&mut self, grid: &mut RoutingGrid, c: usize) {
        self.log(c);
        self.compute(grid, c);
    }

    #[inline]
    fn compute(&self, grid: &mut RoutingGrid, c: usize) {
        self.compute_track(grid, c);
        self.compute_via(grid, c);
    }

    /// Is `c` closed by a class ban of the net being routed? None without classes.
    #[inline]
    fn class_ban(&self, ban: &[u32], c: usize) -> bool {
        ban.get(c).is_some_and(|&b| closed(b, self.cur))
    }

    /// The cost of `c`, which depends on `occ` but not on `vocc`.
    #[inline]
    fn compute_track(&self, grid: &mut RoutingGrid, c: usize) {
        let wall = self.hard && self.occ[c] > 0;
        if self.base[c] == BLOCKED || self.class_ban(&self.cur_track, c) || wall {
            grid.cost[c] = BLOCKED;
            return;
        }
        let h = 1.0 + self.history[c];
        let v = SCALE * self.base[c] as f32 * h * (1.0 + self.present * self.occ[c] as f32);
        // Never below SCALE: `WaveRequest::min_step` (A*) relies on it.
        grid.cost[c] = v.clamp(SCALE, MAX_CELL_COST) as u32;
    }

    /// The via penalty of `c`, which depends on `vocc` but not on `occ`; also where the cell is
    /// closed now, as it may open without another look at the penalty.
    #[inline]
    fn compute_via(&self, grid: &mut RoutingGrid, c: usize) {
        let h = 1.0 + self.history[c];
        let vp = SCALE * h * self.present * self.vocc[c] as f32;
        let wall = self.hard && self.vocc[c] > 0;
        let banned = closed(self.bans.via[c], self.cur) || self.class_ban(&self.cur_via, c);
        grid.via_penalty[c] = if banned || wall {
            INF
        } else {
            let extra = self.bans.via_extra.get(c).copied().unwrap_or(0);
            vp.min(MAX_CELL_COST) as u32 + extra
        };
    }

    pub(super) fn refresh_all(&mut self, grid: &mut RoutingGrid) {
        debug_assert!(!self.delta.recording);
        self.settle(grid);
        for c in 0..grid.cost.len() {
            self.compute(grid, c);
        }
    }

    pub(super) fn add(&mut self, grid: &mut RoutingGrid, net: &NetState, delta: i32) {
        self.add_cells(grid, &net.fp, &net.vfp, delta);
    }

    pub(super) fn add_cells(
        &mut self,
        grid: &mut RoutingGrid,
        fp: &[CellIdx],
        vfp: &[CellIdx],
        delta: i32,
    ) {
        for &c in fp {
            let c = c as usize;
            self.occ[c] = (self.occ[c] as i32 + delta).max(0) as u16;
            self.log(c);
            self.compute_track(grid, c);
        }
        for &c in vfp {
            let c = c as usize;
            self.vocc[c] = (self.vocc[c] as i32 + delta).max(0) as u16;
            self.log(c);
            self.compute_via(grid, c);
        }
    }
}
