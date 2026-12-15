//! Per-net routing state: what has to be connected and the copper found so far.

use std::collections::{BTreeSet, HashMap, HashSet};

use sigil_core::{Board, Fill, LayerId, NetId, Nm};

use super::{
    congestion::{Congestion, PadBans},
    escape::{Escape, Exits, exits},
    geometry::footprints,
    options::RouteOptions,
};
use crate::{
    CellIdx, RoutingGrid,
    grid::{Stroke, existing_copper},
};

#[derive(Clone)]
pub(super) struct NetState {
    pub(super) id: NetId,
    pub(super) terminals: Vec<Vec<CellIdx>>,
    /// The first `planes` terminals are parts of planes with the pads on them, cells in
    /// ascending order. If there are any, the other terminals are connected to the first
    /// one by one (`search::plane_request`) instead of by a growing tree.
    pub(super) planes: usize,
    /// Copper from sealed pads to the terminal cells that stand for them.
    pub(super) escapes: Vec<Escape>,
    pub(super) paths: Vec<Vec<CellIdx>>,
    /// Deduplicated cells of the track footprint (counted once in `occ`).
    pub(super) fp: Vec<CellIdx>,
    /// Deduplicated cells of the via footprint (counted once in `vocc`).
    pub(super) vfp: Vec<CellIdx>,
    /// Cells (on every layer) where this net has a via.
    pub(super) vias: Vec<CellIdx>,
    pub(super) routed: bool,
    /// Connections missing in `paths`: the net is in `open + 1` pieces.
    pub(super) open: usize,
    /// Width of the other nets' tracks that its footprint makes room for.
    pub(super) neighbour_width: Nm,
    /// Current search-window margin (see [`RouteOptions::window_margin`]).
    pub(super) margin: Option<u32>,
}

/// Copper found for one net.
#[derive(Clone, Default)]
pub(super) struct Found {
    /// Each path joins one more terminal to the others.
    pub(super) paths: Vec<Vec<CellIdx>>,
    /// Connections for which there is no way; see [`NetState::open`].
    pub(super) open: usize,
}

/// Replace `net`'s copper with `found` (`None` = unrouted), here and in `cong`.
pub(super) fn install(
    grid: &mut RoutingGrid,
    board: &Board,
    cong: &mut Congestion,
    net: &mut NetState,
    found: Option<Found>,
) {
    cong.add(grid, net, -1);
    (net.fp, net.vfp, net.vias, net.paths, net.routed) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), false);
    net.open = 0;
    if let Some(Found { paths, open }) = found {
        net.open = open;
        let (fp, vfp, vias) = footprints(grid, board, net, &paths);
        (net.fp, net.vfp, net.vias, net.paths, net.routed) = (fp, vfp, vias, paths, true);
        cong.add(grid, net, 1);
    }
}

/// Every net with at least two terminals, unrouted, in routing order
/// (see [`RouteOptions::seed`]).
pub(super) fn net_states(
    grid: &RoutingGrid,
    board: &Board,
    bans: &PadBans,
    options: &RouteOptions,
    fills: &[Fill],
) -> Vec<NetState> {
    let mut order: Vec<NetId> = board.nets.iter().map(|n| n.id).collect();
    let seed = options.seed;
    order.sort_by_cached_key(|&n| {
        let hp = half_perimeter(board, n) as f64;
        if seed == 0 {
            return hp as i64;
        }
        (hp * (unit(seed, n.0 as u64) - 0.5).exp2()) as i64
    });
    let exits = exits(grid, board, bans, options.neck_width);
    let mut terminals = terminals(grid, board, bans, &exits, fills);
    let mut by_net: HashMap<NetId, Vec<Escape>> = HashMap::new();
    for (k, pad) in board.pads.iter().enumerate() {
        if let (Some(net), Some(e)) = (pad.net, exits.escapes.get(&k)) {
            by_net.entry(net).or_default().extend(e.iter().cloned());
        }
    }
    order
        .into_iter()
        .map(|id| {
            let t = terminals.remove(&id).unwrap_or_default();
            (id, t.planes, t.groups)
        })
        .map(|(id, planes, terminals)| NetState {
            id,
            terminals,
            planes,
            escapes: by_net.remove(&id).unwrap_or_default(),
            paths: Vec::new(),
            fp: Vec::new(),
            vfp: Vec::new(),
            vias: Vec::new(),
            routed: false,
            open: 0,
            neighbour_width: neighbour_width(board, id),
            margin: options.window_margin,
        })
        // A net that its planes join completely has nothing to route yet, but the others may
        // cut them (`Router::settle_planes`).
        .filter(|n| n.terminals.len() >= 2 || n.planes > 0)
        .collect()
}

/// What has to be connected, per net: groups of cells, one group per pad. A pad with
/// escapes is reached at their cells. Pads that
/// tracks and vias on `board` already join are one group, which also has the cells on that
/// copper where a new track can end: centre inside the copper (so the joint is a real
/// overlap, not a graze) and far enough from other nets.
///
/// On plane layers the same goes for the parts of a fill: what lies on one part is one
/// group, with the cells where a via lands on it. The biggest part of a plane is a group
/// of its own when no pad is on it. These groups come first.
fn terminals(
    grid: &RoutingGrid,
    board: &Board,
    bans: &PadBans,
    exits: &Exits,
    fills: &[Fill],
) -> HashMap<NetId, Terminals> {
    let groups = if board.tracks.is_empty() && board.vias.is_empty() && fills.is_empty() {
        (0..board.pads.len()).collect()
    } else {
        sigil_core::drc::connected_groups(board, fills)
    };
    let mut out: HashMap<NetId, Vec<Vec<CellIdx>>> = HashMap::new();
    // Group label → position in the net's list.
    let mut at: HashMap<usize, usize> = HashMap::new();
    for (i, (pad, &g)) in board.pads.iter().zip(&groups).enumerate() {
        let Some(net) = pad.net else { continue };
        let list = out.entry(net).or_default();
        let k = *at.entry(g).or_insert(list.len());
        if k == list.len() {
            list.push(Vec::new());
        }
        let centre = pad.layers.iter().map(|&l| grid.cell_of(pad.at, l));
        match exits.escapes.get(&i) {
            // The pad itself may still be joined to a neighbour of the same net.
            Some(e) => {
                list[k].extend(e.iter().map(|e| e.cell));
                list[k].extend(centre.filter(|&c| grid.passable(c, net.0)));
            }
            None => {
                list[k].extend(centre);
                list[k].extend(exits.inner.get(&i).into_iter().flatten());
            }
        }
    }
    for (s, g) in existing_copper(board).zip(&groups[board.pads.len()..]) {
        // Copper that reaches no pad is only an obstacle.
        let Some(&k) = at.get(g) else { continue };
        let Some(list) = out.get_mut(&s.net) else {
            continue;
        };
        list[k].extend(
            landing_cells(grid, &s)
                .into_iter()
                .filter(|&c| grid.passable(c, s.net.0) && bans.track_ok(s.net, c)),
        );
    }
    // Positions of the groups that are on a plane, per net.
    let mut on_plane: HashMap<NetId, BTreeSet<usize>> = HashMap::new();
    let mut first = board.pads.len() + board.tracks.len() + board.vias.len();
    for fill in fills {
        let list = out.entry(fill.net).or_default();
        let mut cells: Vec<Vec<CellIdx>> = vec![Vec::new(); fill.parts()];
        let plane = grid.nx * grid.ny;
        for c in (0..plane).map(|c| c + fill.layer.0 as u32 * plane) {
            if bans.via_ok(fill.net, c) && grid.passable(c, fill.net.0) {
                if let Some(part) = fill.part_at(grid.center_of(c).0) {
                    cells[part].push(c);
                }
            }
        }
        for (part, cells) in cells.into_iter().enumerate() {
            let g = groups[first + part];
            // Islands without a pad are dead copper.
            if cells.is_empty() || !(at.contains_key(&g) || fill.main_part() == Some(part)) {
                continue;
            }
            let k = *at.entry(g).or_insert(list.len());
            if k == list.len() {
                list.push(Vec::new());
            }
            list[k].extend(cells);
            on_plane.entry(fill.net).or_default().insert(k);
        }
        first += fill.parts();
    }
    out.into_iter()
        .map(|(net, mut groups)| {
            for cells in &mut groups {
                let mut seen = HashSet::new();
                cells.retain(|&c| seen.insert(c));
            }
            let on_plane = on_plane.remove(&net).unwrap_or_default();
            let planes = on_plane.len();
            for (to, from) in on_plane.into_iter().enumerate() {
                // `from` ascends, so it is never one of the groups already moved.
                groups.swap(to, from);
                groups[to].sort_unstable();
            }
            (net, Terminals { groups, planes })
        })
        .collect()
}

/// The terminals of a net; see [`NetState`].
#[derive(Default)]
struct Terminals {
    groups: Vec<Vec<CellIdx>>,
    planes: usize,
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

/// The track width of other nets that the footprint of `net` must make room for, so that
/// for every two nets at least one of the footprints keeps the larger clearance between
/// them. A footprint always has room for default-width tracks, so a pair is safe already
/// when the net with the larger clearance is next to a default-width track, or when the
/// wider of two nets with the same clearance is looked at.
fn neighbour_width(board: &Board, net: NetId) -> Nm {
    let default = board.rules.track_width;
    let (w, clr) = (board.track_width_of(net), board.clearance_of(net));
    board
        .nets
        .iter()
        .filter(|n| {
            let c = n.clearance.unwrap_or(board.rules.clearance);
            c < clr || (c == clr && w > default)
        })
        .map(|n| n.track_width.unwrap_or(default))
        .fold(default, Nm::max)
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
