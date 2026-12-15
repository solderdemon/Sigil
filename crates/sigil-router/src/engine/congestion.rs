//! Congestion state of the negotiation and the pad keep-outs that depend on who is
//! routing; both end up as effective costs in the grid.

use std::collections::HashMap;

use sigil_core::{Board, Fill, LayerId, NetId, Pad, plane::MIN_FILL_WIDTH};

use super::{
    SCALE,
    nets::{NetState, max_track_width},
    options::RouteOptions,
};
use crate::{
    CellIdx, RoutingGrid,
    grid::{BLOCKED, NO_OWNER, existing_copper},
    solver::INF,
};

/// Per-cell cost cap: keeps path sums far from `u32::MAX` (paths of up to ~4000 cells).
const MAX_CELL_COST: f32 = 1_000_000.0;

/// Pad keep-out shared by pads of several nets (or a net-less pad): banned for everyone.
pub(super) const MULTI: u32 = u32::MAX - 1;

/// Congestion state + the effective costs written into `grid.cost` / `grid.via_penalty`.
#[derive(Clone)]
pub(super) struct Congestion {
    pub(super) base: Vec<u32>,
    pub(super) history: Vec<f32>,
    pub(super) occ: Vec<u16>,
    pub(super) vocc: Vec<u16>,
    pub(super) present: f32,
    pub(super) bans: PadBans,
    /// Net being routed (its own pad bans are lifted), or `NO_OWNER`.
    cur: u32,
    /// Whether the net being routed is wide (wide bans apply).
    cur_wide: bool,
}

/// Per-cell pad keep-outs for vias and wide tracks: the net whose pad it is (only that
/// net may use the cell), [`MULTI`], or `NO_OWNER`.
#[derive(Clone)]
pub(super) struct PadBans {
    pub(super) via: Vec<u32>,
    /// Empty when no net is wider than the default track.
    pub(super) wide: Vec<u32>,
    /// Extra cost of a via in a small SMD pad (`RouteOptions::via_in_pad_cost`) or at a
    /// thermal spoke (`RouteOptions::via_at_spoke_cost`); empty when there are neither.
    pub(super) via_extra: Vec<u32>,
    /// Cells where `via == net`, per net.
    pub(super) own_via: HashMap<u32, Vec<CellIdx>>,
    /// Every cell with a wide ban.
    pub(super) wide_cells: Vec<CellIdx>,
}

impl PadBans {
    pub(super) fn new(
        grid: &RoutingGrid,
        board: &Board,
        options: &RouteOptions,
        fills: &[Fill],
    ) -> Self {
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
        // Big pads (thermal pads, tabs) have room for a via.
        let small = |p: &&Pad| {
            let b = p.shape.bbox(p.at);
            p.layers.len() == 1 && 2 * b.width().min(b.height()) < 5 * r.via_diameter
        };
        let mut via_extra = Vec::new();
        for pad in board.pads.iter().filter(small) {
            via_extra.resize(grid.len(), 0);
            for c in grid.cells_near_pad(pad, r.via_diameter / 2, 0) {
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
            via_extra,
            own_via,
            wide_cells,
        }
    }
}

impl Congestion {
    /// No copper yet; writes the initial effective costs into `grid`, whose `cost` so far
    /// is the base cost.
    pub(super) fn new(grid: &mut RoutingGrid, bans: PadBans, present: f32) -> Self {
        let cong = Self {
            base: grid.cost.clone(),
            history: vec![0.0; grid.len()],
            occ: vec![0; grid.len()],
            vocc: vec![0; grid.len()],
            present,
            bans,
            cur: NO_OWNER,
            cur_wide: false,
        };
        cong.refresh_all(grid);
        cong
    }

    /// Show the board as `net` sees it: without its own copper, its own pad bans lifted
    /// and, for a wide net, the wide bans in force. Undone by [`Self::put_back`]; between
    /// the two, only read.
    pub(super) fn lift(&mut self, grid: &mut RoutingGrid, board: &Board, net: &NetState) {
        self.add(grid, net, -1);
        let wide = board.track_width_of(net.id) > board.rules.track_width;
        self.begin(grid, net.id, wide);
    }

    /// Undo [`Self::lift`] of `net`.
    pub(super) fn put_back(&mut self, grid: &mut RoutingGrid, net: &NetState) {
        debug_assert_eq!(self.cur, net.id.0, "put back a net that was not lifted");
        self.end(grid);
        self.add(grid, net, 1);
    }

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
            let extra = self.bans.via_extra.get(c).copied().unwrap_or(0);
            vp.min(MAX_CELL_COST) as u32 + extra
        };
    }

    pub(super) fn refresh_all(&self, grid: &mut RoutingGrid) {
        for c in 0..grid.cost.len() {
            self.update(grid, c);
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
            self.update(grid, c);
        }
        for &c in vfp {
            let c = c as usize;
            self.vocc[c] = (self.vocc[c] as i32 + delta).max(0) as u16;
            self.update(grid, c);
        }
    }
}
