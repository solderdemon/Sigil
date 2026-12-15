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

/// Escapes of every sealed pad, by index into `board.pads`. Escapes of different nets keep
/// their clearance from each other, so any of them can be used together.
pub(super) fn escapes(
    grid: &RoutingGrid,
    board: &Board,
    bans: &PadBans,
) -> HashMap<usize, Vec<Escape>> {
    let mut out = HashMap::new();
    let mut index: Option<ClearanceIndex> = None;
    for (k, pad) in board.pads.iter().enumerate() {
        let Some(net) = pad.net else { continue };
        let wide = !bans.wide.is_empty() && board.track_width_of(net) > board.rules.track_width;
        let open = |c| open(grid, bans, net, wide, c);
        if pad.layers.iter().any(|&l| open(grid.cell_of(pad.at, l))) {
            continue;
        }
        let index = index.get_or_insert_with(|| ClearanceIndex::new(board));
        let mut found = Vec::new();
        for &layer in &pad.layers {
            for dir in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                if let Some(e) = escape(grid, board, index, pad, net, layer, dir, open) {
                    for t in &e.tracks {
                        index.insert_track(t);
                    }
                    found.push(e);
                }
            }
        }
        if !found.is_empty() {
            out.insert(k, found);
        }
    }
    out
}

/// Can `net` get from `start` out of its own pad rings: to a free cell, or to one where it
/// may place a via?
fn open(grid: &RoutingGrid, bans: &PadBans, net: NetId, wide: bool, start: CellIdx) -> bool {
    let plane = grid.nx * grid.ny;
    let own = |ban: u32| ban == NO_OWNER || ban == net.0;
    let usable = |c: CellIdx| grid.passable(c, net.0) && (!wide || own(bans.wide[c as usize]));
    if !usable(start) {
        return false;
    }
    let mut seen = HashSet::from([start]);
    let mut queue = VecDeque::from([start]);
    while let Some(c) = queue.pop_front() {
        let (x, y, l) = grid.coords(c);
        let via = own(bans.via[c as usize])
            && (0..grid.nl).any(|o| o != l && usable(c % plane + o * plane));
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
/// an `open` cell and keeps every clearance on the real shapes.
#[allow(clippy::too_many_arguments)]
fn escape(
    grid: &RoutingGrid,
    board: &Board,
    index: &ClearanceIndex,
    pad: &Pad,
    net: NetId,
    layer: LayerId,
    (dx, dy): (Nm, Nm),
    open: impl Fn(CellIdx) -> bool,
) -> Option<Escape> {
    let p = pad.at;
    let half = {
        let b = pad.shape.bbox(p);
        if dx != 0 { b.width() } else { b.height() }
    } / 2;
    let track = |a: Point, b: Point| Track {
        start: a,
        end: b,
        width: board.track_width_of(net),
        layer,
        net,
    };
    let (px, py, l) = grid.coords(grid.cell_of(p, layer));
    let steps = (half + REACH) / grid.pitch;
    for k in 0..=steps {
        // The cell on the pad's axis (it contains it), then the nearer one beside it.
        let (x, y) = (px as Nm + dx * k, py as Nm + dy * k);
        let centre = grid.center_of(grid.idx(px, py, l)).0;
        let off = if dx != 0 {
            (0, if p.y < centre.y { -1 } else { 1 })
        } else {
            (if p.x < centre.x { -1 } else { 1 }, 0)
        };
        for (x, y) in [(x, y), (x + off.0, y + off.1)] {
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
