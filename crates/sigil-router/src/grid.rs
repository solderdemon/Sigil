//! Uniform 3-D routing grid (x, y, layer).
//!
//! Each cell has a base `cost` (u32, [`BLOCKED`] = impassable) and an `owner` net
//! ([`NO_OWNER`] = free). A cell owned by another net is impassable for the net being
//! routed. Both arrays are flat `Vec<u32>` so they upload to the GPU as-is.

use sigil_core::{
    Board, Keepout, LayerId, NetId, Nm, Pad, PadShape, Point, Rect, point_segment_distance,
};

use crate::RouteError;

pub type CellIdx = u32;

pub const BLOCKED: u32 = u32::MAX;
pub const NO_OWNER: u32 = u32::MAX;

/// Hard cap so a typo in `pitch` does not allocate 40 GB.
pub const MAX_CELLS: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct RoutingGrid {
    pub nx: u32,
    pub ny: u32,
    pub nl: u32,
    pub pitch: Nm,
    pub origin: Point,
    pub cost: Vec<u32>,
    pub owner: Vec<u32>,
    /// Extra cost of placing a via *into* this cell (on top of `cost` + `via_cost`).
    /// The router uses it for congestion of via keep-outs, which are larger than track ones.
    pub via_penalty: Vec<u32>,
    /// Extra cost of an in-plane step, per layer: `[2l]` horizontal, `[2l + 1]` vertical.
    /// The router uses it for a preferred routing direction per layer.
    pub dir_extra: Vec<u32>,
    /// 45° steps allowed (8-neighbourhood in the plane; see `solver::step_cost`).
    pub diagonal: bool,
    /// Extra cost of a 45° step, per layer.
    pub diag_extra: Vec<u32>,
    /// Cost of each 45° of turn between consecutive in-plane steps (a 90° bend costs
    /// twice this); `0` = no bend cost. Makes the search state (cell, direction): see
    /// `solver::turn_cost`. CPU A* only.
    pub bend_cost: u32,
}

/// A track or via that was on the board before routing: the segment `a`–`b` drawn with a
/// round pen of `width`, on `layers`.
pub struct Stroke {
    pub net: NetId,
    pub a: Point,
    pub b: Point,
    pub width: Nm,
    pub layers: Vec<u32>,
    /// `0` for a track.
    pub drill: Nm,
    /// What copper of other nets keeps from it, if it does not ask for more.
    pub clearance: Nm,
}

/// Tracks, then vias of `board`, in board order.
pub fn existing_copper(board: &Board) -> impl Iterator<Item = Stroke> + '_ {
    let tracks = board.tracks.iter().map(|t| Stroke {
        net: t.net,
        a: t.start,
        b: t.end,
        width: t.width,
        layers: vec![t.layer.0 as u32],
        drill: 0,
        clearance: board.clearance_of(t.net),
    });
    let vias = board.vias.iter().map(|v| Stroke {
        net: v.net,
        a: v.at,
        b: v.at,
        width: v.diameter,
        layers: (v.from.0.min(v.to.0)..=v.from.0.max(v.to.0))
            .map(u32::from)
            .collect(),
        drill: v.drill,
        clearance: board.via_clearance(v),
    });
    tracks.chain(vias)
}

impl RoutingGrid {
    pub fn new(area: Rect, pitch: Nm, layers: u32) -> Result<Self, RouteError> {
        if pitch <= 0 {
            return Err(RouteError::InvalidBoard("grid pitch must be > 0".into()));
        }
        if layers == 0 {
            return Err(RouteError::InvalidBoard(
                "board has no copper layers".into(),
            ));
        }
        let nx = (area.width() + pitch - 1) / pitch;
        let ny = (area.height() + pitch - 1) / pitch;
        if nx <= 0 || ny <= 0 {
            return Err(RouteError::InvalidBoard("board outline is empty".into()));
        }
        let cells = nx as usize * ny as usize * layers as usize;
        if cells > MAX_CELLS {
            return Err(RouteError::GridTooLarge {
                cells,
                limit: MAX_CELLS,
            });
        }
        Ok(Self {
            nx: nx as u32,
            ny: ny as u32,
            nl: layers,
            pitch,
            origin: area.min,
            cost: vec![1; cells],
            owner: vec![NO_OWNER; cells],
            via_penalty: vec![0; cells],
            dir_extra: vec![0; 2 * layers as usize],
            diagonal: false,
            diag_extra: vec![0; layers as usize],
            bend_cost: 0,
        })
    }

    /// Rasterise a board. The grid starts at the outline's corner or up to one cell before
    /// it, so that its lines run through narrow gaps between pads ([`crate::align`]):
    /// 1. cells outside the board edge polygon are blocked;
    /// 2. pad copper is owned by its net (net-less pads block);
    /// 3. a clearance ring around each pad (exact distance to the pad shape, sized for a
    ///    track of the default width) is owned by its net; where rings of different nets
    ///    overlap, and around a net-less pad, it is blocked (so is copper of a pad where a
    ///    track would be too close to another net's pad);
    /// 4. tracks and vias already on the board get the same ring (owned by their net);
    /// 5. cells where a default-width track would be too close to a keep-out are blocked.
    ///
    /// Vias and wider tracks need more room from pads; the router handles that per net
    /// (see `engine`), because the room depends on who is routing.
    pub fn from_board(board: &Board, pitch: Nm) -> Result<Self, RouteError> {
        let layers = board.copper_layer_count() as u32;
        let mut g = Self::new(board.outline, pitch, layers)?;
        let half = board.rules.track_width / 2;
        let shift = crate::align::grid_shift(
            board,
            pitch,
            |clearance| g.track_keepout(clearance + half),
            g.track_keepout(board.rules.edge_clearance + half),
        );
        if shift != Point::new(0, 0) {
            let o = board.outline;
            let min = Point::new(o.min.x - shift.x, o.min.y - shift.y);
            g = Self::new(Rect::new(min, o.max), pitch, layers)?;
        }
        // Default-width tracks keep `edge_clearance` from the edge; vias and wide tracks
        // get their larger margins as router bans (see `engine::PadBans`).
        let margin = g.track_keepout(board.rules.edge_clearance + board.rules.track_width / 2);
        let edge = g.edge_distances(board);
        let plane = (g.nx * g.ny) as usize;
        for l in 0..g.nl as usize {
            for (i, &d) in edge.iter().enumerate() {
                if d < margin as f64 {
                    g.cost[l * plane + i] = BLOCKED;
                }
            }
        }
        // Pad copper (centre inside the pad) + the pad's own centre cell, so tiny pads
        // still have a terminal. Pads win over neighbours' clearance rings.
        for pad in &board.pads {
            let r = pad.shape.bbox(pad.at);
            for &layer in &pad.layers {
                let l = layer.0 as u32;
                let cells: Vec<CellIdx> = g
                    .cells_centered_in(r, l)
                    .filter(|&c| match pad.shape {
                        PadShape::Polygon { .. } => {
                            pad.shape.distance(pad.at, g.center_of(c).0) == 0.0
                        }
                        _ => true,
                    })
                    .chain(std::iter::once(g.cell_of(pad.at, layer)))
                    .collect();
                for c in cells {
                    match pad.net {
                        Some(net) => g.owner[c as usize] = net.0,
                        None => g.cost[c as usize] = BLOCKED,
                    }
                }
            }
        }
        // Clearance ring: a centre line closer than clearance + half width to the pad edge.
        // Owned cells are pad copper so far; net-less rings block everything else.
        let copper: Vec<bool> = g.owner.iter().map(|&o| o != NO_OWNER).collect();
        for pad in &board.pads {
            let clearance = board.pad_clearance(pad);
            let exact = (clearance + board.rules.track_width / 2) as f64;
            let keepout = g.track_keepout(clearance + board.rules.track_width / 2);
            for &layer in &pad.layers {
                let cells: Vec<CellIdx> = g.cells_near_pad(pad, keepout, layer.0 as u32).collect();
                for c in cells {
                    let near = || pad.shape.distance(pad.at, g.center_of(c).0) < exact;
                    if copper[c as usize] {
                        // Copper of another pad stays reachable for its net unless a track
                        // there would really be too close.
                        let own = pad.net.is_some_and(|n| g.owner[c as usize] == n.0);
                        if !own && near() {
                            g.cost[c as usize] = BLOCKED;
                        }
                        continue;
                    }
                    let c = c as usize;
                    match pad.net {
                        Some(net) if g.owner[c] == NO_OWNER || g.owner[c] == net.0 => {
                            g.owner[c] = net.0
                        }
                        // In the rings of two nets (tightly spaced pads): too close to
                        // one of them for either, so for everyone.
                        _ => g.cost[c] = BLOCKED,
                    }
                }
            }
        }
        for s in existing_copper(board) {
            let exact = s.clearance + board.rules.track_width / 2;
            for &layer in &s.layers {
                let cells: Vec<_> = g
                    .cells_near_stroke(&s, g.track_keepout(exact), layer)
                    .collect();
                for (c, d) in cells {
                    let c = c as usize;
                    let own = g.owner[c] == s.net.0;
                    if copper[c] {
                        // A pad of another net stays reachable unless a track there
                        // would really be too close.
                        if !own && d < exact as f64 {
                            g.cost[c] = BLOCKED;
                        }
                    } else if own || g.owner[c] == NO_OWNER {
                        g.owner[c] = s.net.0;
                    } else {
                        g.cost[c] = BLOCKED;
                    }
                }
            }
        }
        for k in board.keepouts.iter().filter(|k| k.tracks) {
            let keepout = g.track_keepout(k.clearance(&board.rules) + board.rules.track_width / 2);
            for l in (0..g.nl).filter(|&l| k.on_layer(LayerId(l as u8))) {
                for c in g.cells_near_keepout(k, keepout, l) {
                    g.cost[c as usize] = BLOCKED;
                }
            }
        }
        Ok(g)
    }

    /// Cells of `layer` whose centre is strictly closer than `dist` to the copper of `s`,
    /// with that distance (`<= 0` inside).
    pub fn cells_near_stroke<'a>(
        &'a self,
        s: &'a Stroke,
        dist: Nm,
        layer: u32,
    ) -> impl Iterator<Item = (CellIdx, f64)> + 'a {
        let r = Rect::new(
            Point::new(s.a.x.min(s.b.x), s.a.y.min(s.b.y)),
            Point::new(s.a.x.max(s.b.x), s.a.y.max(s.b.y)),
        );
        self.cells_in_rect(r.inflate(dist + s.width / 2), layer)
            .map(move |c| {
                let p = self.center_of(c).0;
                (
                    c,
                    point_segment_distance(p, s.a, s.b) - s.width as f64 / 2.0,
                )
            })
            .filter(move |&(_, d)| d < dist as f64)
    }

    /// Cells of `layer` whose centre is strictly closer than `dist` to the area `k`.
    pub fn cells_near_keepout(&self, k: &Keepout, dist: Nm, layer: u32) -> Vec<CellIdx> {
        let Some(r) = k.bbox() else {
            return Vec::new();
        };
        self.cells_in_rect(r.inflate(dist), layer)
            .filter(|&c| {
                let p = self.center_of(c).0;
                k.distance(p, p) < dist as f64
            })
            .collect()
    }

    /// Centre-to-obstacle distance a track's cells must keep so that the **whole** track
    /// (straight segments between adjacent cell centres) stays `dist` away from a convex
    /// obstacle. Testing only centres is not enough: a segment can pass closer to a round
    /// pad than both its ends. Median formula: if both ends of a segment of length `p` are
    /// at least `sqrt(dist² + (p/2)²)` from a point `q`, its midpoint is at least `dist`
    /// from `q` — for the obstacle's point nearest to the midpoint, too.
    pub fn track_keepout(&self, dist: Nm) -> Nm {
        let (d, h) = (dist as f64, self.pitch as f64 / 2.0);
        (d * d + h * h).sqrt().ceil() as Nm
    }

    /// Cells of `layer` whose centre is strictly closer than `dist` to the copper of `pad`.
    pub fn cells_near_pad<'a>(
        &'a self,
        pad: &'a Pad,
        dist: Nm,
        layer: u32,
    ) -> impl Iterator<Item = CellIdx> + 'a {
        self.cells_in_rect(pad.shape.bbox(pad.at).inflate(dist), layer)
            .filter(move |&c| pad.shape.distance(pad.at, self.center_of(c).0) < dist as f64)
    }

    /// Per cell of one layer plane: distance of its centre to the board edge (the
    /// `boundary` polygons, else the `outline` rectangle), `0` outside the board.
    pub fn edge_distances(&self, board: &Board) -> Vec<f64> {
        let polys = board.boundaries();
        let edges: Vec<((f64, f64), (f64, f64))> = polys
            .iter()
            .flat_map(|poly| {
                (0..poly.len()).map(|i| {
                    let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
                    ((a.x as f64, a.y as f64), (b.x as f64, b.y as f64))
                })
            })
            .collect();
        let mut out = Vec::with_capacity((self.nx * self.ny) as usize);
        for y in 0..self.ny {
            for x in 0..self.nx {
                let (c, _) = self.center_of(self.idx(x, y, 0));
                if !board.contains_point(c) {
                    out.push(0.0);
                    continue;
                }
                let (px, py) = (c.x as f64, c.y as f64);
                let d = edges
                    .iter()
                    .map(|&((ax, ay), (bx, by))| {
                        let (dx, dy) = (bx - ax, by - ay);
                        let len2 = dx * dx + dy * dy;
                        let t = if len2 == 0.0 {
                            0.0
                        } else {
                            (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0)
                        };
                        (px - ax - t * dx).hypot(py - ay - t * dy)
                    })
                    .fold(f64::INFINITY, f64::min);
                out.push(d);
            }
        }
        out
    }

    pub fn len(&self) -> usize {
        self.cost.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cost.is_empty()
    }

    #[inline]
    pub fn idx(&self, x: u32, y: u32, l: u32) -> CellIdx {
        (l * self.ny + y) * self.nx + x
    }

    #[inline]
    pub fn coords(&self, i: CellIdx) -> (u32, u32, u32) {
        let plane = self.nx * self.ny;
        let l = i / plane;
        let r = i % plane;
        (r % self.nx, r / self.nx, l)
    }

    /// Cell containing `p` (clamped to the grid).
    pub fn cell_of(&self, p: Point, layer: LayerId) -> CellIdx {
        let cx = ((p.x - self.origin.x) / self.pitch).clamp(0, self.nx as i64 - 1) as u32;
        let cy = ((p.y - self.origin.y) / self.pitch).clamp(0, self.ny as i64 - 1) as u32;
        self.idx(cx, cy, layer.0 as u32)
    }

    pub fn center_of(&self, i: CellIdx) -> (Point, LayerId) {
        let (x, y, l) = self.coords(i);
        let p = Point::new(
            self.origin.x + x as Nm * self.pitch + self.pitch / 2,
            self.origin.y + y as Nm * self.pitch + self.pitch / 2,
        );
        (p, LayerId(l as u8))
    }

    /// Is cell `i` usable by `net`?
    #[inline]
    pub fn passable(&self, i: CellIdx, net: u32) -> bool {
        let i = i as usize;
        self.cost[i] != BLOCKED && (self.owner[i] == NO_OWNER || self.owner[i] == net)
    }

    pub fn cell_range(&self, r: Rect) -> Option<(u32, u32, u32, u32)> {
        let to_x = |v: Nm| ((v - self.origin.x) / self.pitch).clamp(0, self.nx as i64 - 1) as u32;
        let to_y = |v: Nm| ((v - self.origin.y) / self.pitch).clamp(0, self.ny as i64 - 1) as u32;
        let (x0, x1) = (to_x(r.min.x), to_x(r.max.x));
        let (y0, y1) = (to_y(r.min.y), to_y(r.max.y));
        (x0 <= x1 && y0 <= y1).then_some((x0, y0, x1, y1))
    }

    pub fn block_rect(&mut self, r: Rect, layer: LayerId) {
        if let Some((x0, y0, x1, y1)) = self.cell_range(r) {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let i = self.idx(x, y, layer.0 as u32) as usize;
                    self.cost[i] = BLOCKED;
                }
            }
        }
    }

    /// Cells of `layer` whose **centre** is strictly closer than `dist` to `p` (Euclidean).
    /// This is the exact clearance test on the grid: a centre line at distance ≥ `dist` is legal.
    pub fn cells_within(
        &self,
        p: Point,
        dist: Nm,
        layer: u32,
    ) -> impl Iterator<Item = CellIdx> + '_ {
        let r = Rect::from_center(p, 2 * dist, 2 * dist);
        let d2 = (dist as i128) * (dist as i128);
        self.cells_in_rect(r, layer).filter(move |&c| {
            let (q, _) = self.center_of(c);
            let (dx, dy) = ((q.x - p.x) as i128, (q.y - p.y) as i128);
            dx * dx + dy * dy < d2
        })
    }

    /// Cells of `layer` whose centre lies strictly inside `r`.
    pub fn cells_centered_in(&self, r: Rect, layer: u32) -> impl Iterator<Item = CellIdx> + '_ {
        self.cells_in_rect(r, layer).filter(move |&c| {
            let (q, _) = self.center_of(c);
            q.x > r.min.x && q.x < r.max.x && q.y > r.min.y && q.y < r.max.y
        })
    }

    /// Indices of the cells of `layer` whose area intersects `r`.
    pub fn cells_in_rect(&self, r: Rect, layer: u32) -> impl Iterator<Item = CellIdx> + '_ {
        self.cell_range(r)
            .into_iter()
            .flat_map(move |(x0, y0, x1, y1)| {
                (y0..=y1).flat_map(move |y| (x0..=x1).map(move |x| self.idx(x, y, layer)))
            })
    }

    /// Give all cells in `r` to `net`, overriding other owners (pad copper itself).
    pub fn claim_rect_force(&mut self, r: Rect, layer: LayerId, net: NetId) {
        if let Some((x0, y0, x1, y1)) = self.cell_range(r) {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let i = self.idx(x, y, layer.0 as u32) as usize;
                    self.owner[i] = net.0;
                }
            }
        }
    }

    /// Give free cells in `r` to `net` (cells owned by other nets are left alone).
    pub fn claim_rect(&mut self, r: Rect, layer: LayerId, net: NetId) {
        if let Some((x0, y0, x1, y1)) = self.cell_range(r) {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let i = self.idx(x, y, layer.0 as u32) as usize;
                    if self.owner[i] == NO_OWNER {
                        self.owner[i] = net.0;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_core::{Net, mm};

    /// Two pads of different nets 0.22 mm apart (TO-92 style): the cells between them are
    /// in both clearance rings and must be usable by neither net.
    #[test]
    fn overlapping_rings_block_for_everyone() {
        let mut b = Board::with_signal_layers(
            Rect::new(Point::new(0, 0), Point::new(mm(10.0), mm(10.0))),
            1,
        );
        b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
        for (x, net) in [(4.365, 1), (5.635, 2)] {
            b.pads.push(Pad {
                name: None,
                at: Point::new(mm(x), mm(5.0)),
                shape: PadShape::Rect {
                    w: mm(1.05),
                    h: mm(1.5),
                },
                layers: vec![LayerId(0)],
                net: Some(NetId(net)),
                drill: None,
                clearance: None,
            });
        }
        let g = RoutingGrid::from_board(&b, mm(0.1)).unwrap();
        let mid = g.cell_of(Point::new(mm(5.0), mm(5.0)), LayerId(0));
        assert!(!g.passable(mid, 1) && !g.passable(mid, 2));
        // Pad copper itself stays reachable for its own net.
        let a = g.cell_of(Point::new(mm(4.365), mm(5.0)), LayerId(0));
        assert!(g.passable(a, 1) && !g.passable(a, 2));
    }
}
