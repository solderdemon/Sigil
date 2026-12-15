//! Per-net routing state: what has to be connected and the copper found so far.

use std::collections::{BTreeSet, HashMap, HashSet};

use sigil_core::{Board, Fill, LayerId, NetId, Nm};

use super::{
    congestion::{Congestion, PadBans},
    escape::{Escape, escapes},
    geometry::footprints,
    options::RouteOptions,
};
use crate::{
    CellIdx, RoutingGrid,
    grid::{NO_OWNER, Stroke, existing_copper},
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
    /// Current search-window margin (see [`RouteOptions::window_margin`]).
    pub(super) margin: Option<u32>,
}

/// Replace `net`'s copper with `paths` (`None` = unrouted), here and in `cong`.
pub(super) fn install(
    grid: &mut RoutingGrid,
    board: &Board,
    cong: &mut Congestion,
    net: &mut NetState,
    paths: Option<Vec<Vec<CellIdx>>>,
) {
    cong.add(grid, net, -1);
    (net.fp, net.vfp, net.vias, net.paths, net.routed) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), false);
    if let Some(paths) = paths {
        let (fp, vfp, vias) = footprints(grid, board, net.id, &paths, &net.escapes);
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
    let escapes = escapes(grid, board, bans);
    let mut terminals = terminals(grid, board, bans, &escapes, fills);
    let mut by_net: HashMap<NetId, Vec<Escape>> = HashMap::new();
    for (k, pad) in board.pads.iter().enumerate() {
        if let (Some(net), Some(e)) = (pad.net, escapes.get(&k)) {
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
            margin: options.window_margin,
        })
        .filter(|n| n.terminals.len() >= 2)
        .collect()
}

/// What has to be connected, per net: groups of cells, one group per pad. A pad with
/// `escapes` is reached at their cells. Pads that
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
    escapes: &HashMap<usize, Vec<Escape>>,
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
        match escapes.get(&i) {
            // The pad itself may still be joined to a neighbour of the same net.
            Some(e) => {
                list[k].extend(e.iter().map(|e| e.cell));
                list[k].extend(centre.filter(|&c| grid.passable(c, net.0)));
            }
            None => list[k].extend(centre),
        }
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
    // Positions of the groups that are on a plane, per net.
    let mut on_plane: HashMap<NetId, BTreeSet<usize>> = HashMap::new();
    let mut first = board.pads.len() + board.tracks.len() + board.vias.len();
    for fill in fills {
        let list = out.entry(fill.net).or_default();
        let mut cells: Vec<Vec<CellIdx>> = vec![Vec::new(); fill.parts()];
        let plane = grid.nx * grid.ny;
        for c in (0..plane).map(|c| c + fill.layer.0 as u32 * plane) {
            let via = [NO_OWNER, fill.net.0].contains(&bans.via[c as usize]);
            if via && grid.passable(c, fill.net.0) {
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

pub(super) fn max_track_width(board: &Board) -> Nm {
    board
        .nets
        .iter()
        .map(|n| board.track_width_of(n.id))
        .fold(board.rules.track_width, Nm::max)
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
