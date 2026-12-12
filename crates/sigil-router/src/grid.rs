//! Uniform 3-D routing grid (x, y, layer).
//!
//! Each cell has a base `cost` (u32, [`BLOCKED`] = impassable) and an `owner` net
//! ([`NO_OWNER`] = free). A cell owned by another net is impassable for the net being
//! routed. Both arrays are flat `Vec<u32>` so they upload to the GPU as-is.

use sigil_core::{Board, LayerId, NetId, Nm, Point, Rect};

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
        })
    }

    /// Rasterise a board: pads (inflated by clearance + half track) become owned by their net,
    /// net-less pads become blocked.
    pub fn from_board(board: &Board, pitch: Nm) -> Result<Self, RouteError> {
        let mut g = Self::new(board.outline, pitch, board.copper_layer_count() as u32)?;
        let keepout = board.rules.clearance + board.rules.track_width / 2;
        for pad in &board.pads {
            let r = pad.shape.bbox(pad.at).inflate(keepout);
            for &layer in &pad.layers {
                match pad.net {
                    Some(net) => g.claim_rect(r, layer, net),
                    None => g.block_rect(r, layer),
                }
            }
        }
        Ok(g)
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

    fn cell_range(&self, r: Rect) -> Option<(u32, u32, u32, u32)> {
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
