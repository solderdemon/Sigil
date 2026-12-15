//! Exact ways out of pads that the grid cannot leave (ADR-0009).
//!
//! Between the neighbours of a fine-pitch pin the legal strip for a centre line can be
//! narrower than the grid pitch (0.5 mm pitch, 0.35 mm pads, 0.2 mm track and clearance:
//! 0.05 mm), so whether a cell centre falls into it is luck. Such a *sealed* pad gets
//! escapes: straight copper along the pad's axis, off the grid, then a 45° jog onto the
//! first cell from which the net can go on. The search starts and ends at that cell; the
//! escape is added to the net's footprints and to its copper when a path uses it.

use std::collections::{HashMap, HashSet, VecDeque};

use sigil_core::{Board, LayerId, NetId, Nm, Pad, Point, Track, drc::ClearanceIndex};

use super::congestion::PadBans;
use crate::{CellIdx, RoutingGrid, grid::NO_OWNER};

/// How far past the pad's copper an escape may go.
const REACH: Nm = 1_500_000;

/// Orders of the pads that are tried, with and without cells beside the pad's axis.
const ROUNDS: usize = 8;

/// Copper from a pad's centre to the centre of `cell`.
#[derive(Debug, Clone)]
pub(super) struct Escape {
    pub(super) cell: CellIdx,
    pub(super) tracks: Vec<Track>,
}

/// The escapes that `paths` end at (a path may end at those of several pads).
pub(super) fn used<'a>(
    escapes: &'a [Escape],
    paths: &'a [Vec<CellIdx>],
) -> impl Iterator<Item = &'a Escape> {
    let ends: HashSet<CellIdx> = paths
        .iter()
        .flat_map(|p| [p.first(), p.last()])
        .flatten()
        .copied()
        .collect();
    escapes.iter().filter(move |e| ends.contains(&e.cell))
}

/// The ways out of the sealed pads, by index into `board.pads`.
#[derive(Default)]
pub(super) struct Exits {
    /// Escapes of different nets keep their clearance from each other, so any of them can
    /// be used together.
    pub(super) escapes: HashMap<usize, Vec<Escape>>,
    /// For pads without an escape: cells in their copper, off the centre, from which the
    /// net can go on (a pad that reaches over the board edge, for example).
    pub(super) inner: HashMap<usize, Vec<CellIdx>>,
}

pub(super) fn exits(grid: &RoutingGrid, board: &Board, bans: &PadBans) -> Exits {
    let is_open = |net, c| open(grid, bans, net, c);
    let mut order: Vec<(usize, NetId)> = Vec::new();
    for (k, pad) in board.pads.iter().enumerate() {
        let Some(net) = pad.net else { continue };
        if !(pad.layers.iter()).any(|&l| is_open(net, grid.cell_of(pad.at, l))) {
            order.push((k, net));
        }
    }
    let mut exits = Exits::default();
    if order.is_empty() {
        return exits;
    }
    // In a row of pins without room to spare, the jogs fit only in the right order, the pin
    // in front first, and all to the same side. So the pads that got nothing go first in
    // the next round, and the second half of the rounds only takes cells on the pad's axis.
    let mut index = ClearanceIndex::new(board);
    let mut fewest = usize::MAX;
    let first = order.clone();
    for round in 0..2 * ROUNDS {
        if round == ROUNDS {
            order.clone_from(&first);
        }
        let two_cells = round < ROUNDS;
        let (mut found, mut tracks) = (HashMap::new(), Vec::new());
        let (mut failed, mut rest) = (Vec::new(), Vec::new());
        for &(k, net) in &order {
            let pad = &board.pads[k];
            let mut mine = Vec::new();
            for &layer in &pad.layers {
                for dir in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    let open = |c| is_open(net, c);
                    if let Some(e) =
                        escape(grid, board, &index, pad, net, layer, dir, two_cells, open)
                    {
                        tracks.extend(e.tracks.iter().map(|t| index.insert_track(t)));
                        mine.push(e);
                    }
                }
            }
            if !mine.is_empty() {
                found.insert(k, mine);
                rest.push((k, net));
            } else if tracks.is_empty() {
                // Nobody was in its way: nothing to gain from another order.
                exits.inner.insert(k, Vec::new());
            } else {
                failed.push((k, net));
            }
        }
        tracks.into_iter().for_each(|id| index.remove(id));
        if failed.len() < fewest {
            fewest = failed.len();
            exits.escapes = found;
        }
        if failed.is_empty() {
            break;
        }
        failed.append(&mut rest);
        order = failed;
    }
    exits.inner = (order.iter().map(|&(k, _)| k))
        .chain(exits.inner.into_keys())
        .filter(|k| !exits.escapes.contains_key(k))
        .map(|k| (k, inner_cells(grid, &board.pads[k], is_open)))
        .collect();
    exits
}

/// The cells in the copper of `pad` from which its net can go on.
fn inner_cells(
    grid: &RoutingGrid,
    pad: &Pad,
    open: impl Fn(NetId, CellIdx) -> bool,
) -> Vec<CellIdx> {
    let Some(net) = pad.net else {
        return Vec::new();
    };
    (pad.layers.iter())
        .flat_map(|l| grid.cells_near_pad(pad, 1, l.0 as u32))
        .filter(|&c| open(net, c))
        .collect()
}

/// Can `net` get from `start` out of its own pad rings: to a free cell, or to one where it
/// may place a via?
fn open(grid: &RoutingGrid, bans: &PadBans, net: NetId, start: CellIdx) -> bool {
    let plane = grid.nx * grid.ny;
    let usable = |c: CellIdx| grid.passable(c, net.0) && bans.track_ok(net, c);
    if !usable(start) {
        return false;
    }
    let mut seen = HashSet::from([start]);
    let mut queue = VecDeque::from([start]);
    while let Some(c) = queue.pop_front() {
        let (x, y, l) = grid.coords(c);
        let via =
            bans.via_ok(net, c) && (0..grid.nl).any(|o| o != l && usable(c % plane + o * plane));
        if via || grid.owner[c as usize] == NO_OWNER {
            return true;
        }
        let near = [
            (x > 0).then(|| c - 1),
            (x + 1 < grid.nx).then(|| c + 1),
            (y > 0).then(|| c - grid.nx),
            (y + 1 < grid.ny).then(|| c + grid.nx),
        ];
        for n in near.into_iter().flatten() {
            if usable(n) && seen.insert(n) {
                queue.push_back(n);
            }
        }
    }
    false
}

/// The shortest escape of `pad` on `layer` in direction `(dx, dy)` (one is 0) that ends at
/// an `open` cell and keeps every clearance on the real shapes. A net wider than the default
/// width may be necked down to it here, when its own width does not fit.
#[allow(clippy::too_many_arguments)]
fn escape(
    grid: &RoutingGrid,
    board: &Board,
    index: &ClearanceIndex,
    pad: &Pad,
    net: NetId,
    layer: LayerId,
    (dx, dy): (Nm, Nm),
    two_cells: bool,
    open: impl Fn(CellIdx) -> bool,
) -> Option<Escape> {
    let p = pad.at;
    let half = {
        let b = pad.shape.bbox(p);
        if dx != 0 { b.width() } else { b.height() }
    } / 2;
    let (px, py, l) = grid.coords(grid.cell_of(p, layer));
    let steps = (half + REACH) / grid.pitch;
    let full = board.track_width_of(net);
    let neck = (board.rules.track_width < full).then_some(board.rules.track_width);
    for (width, k) in
        (std::iter::once(full).chain(neck)).flat_map(|w| (0..=steps).map(move |k| (w, k)))
    {
        let track = |start: Point, end: Point| Track {
            start,
            end,
            width,
            layer,
            net,
        };
        // The cell on the pad's axis (it contains it), then the nearer one beside it.
        let (x, y) = (px as Nm + dx * k, py as Nm + dy * k);
        let centre = grid.center_of(grid.idx(px, py, l)).0;
        let off = if dx != 0 {
            (0, if p.y < centre.y { -1 } else { 1 })
        } else {
            (if p.x < centre.x { -1 } else { 1 }, 0)
        };
        for (x, y) in [(x, y), (x + off.0, y + off.1)][..1 + two_cells as usize]
            .iter()
            .copied()
        {
            if x < 0 || y < 0 || x >= grid.nx as Nm || y >= grid.ny as Nm {
                continue;
            }
            let cell = grid.idx(x as u32, y as u32, l);
            let g = grid.center_of(cell).0;
            // Along the axis and beside it.
            let (along, beside) = if dx != 0 {
                ((g.x - p.x) * dx, (g.y - p.y).abs())
            } else {
                ((g.y - p.y) * dy, (g.x - p.x).abs())
            };
            if along < beside || along == 0 || !open(cell) {
                continue;
            }
            let a = Point::new(p.x + dx * (along - beside), p.y + dy * (along - beside));
            let tracks: Vec<Track> = [track(p, a), track(a, g)]
                .into_iter()
                .filter(|t| t.start != t.end)
                .collect();
            if tracks.iter().all(|t| index.track_fits(t)) {
                return Some(Escape { cell, tracks });
            }
        }
    }
    None
}
