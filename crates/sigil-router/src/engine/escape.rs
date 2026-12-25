//! Exact ways out of pads that the grid cannot leave (ADR-0009).
//!
//! Between the neighbours of a fine-pitch pin the legal strip for a centre line can be
//! narrower than the grid pitch (0.5 mm pitch, 0.35 mm pads, 0.2 mm track and clearance:
//! 0.05 mm), so whether a cell centre falls into it is luck. Such a *sealed* pad gets
//! escapes: straight copper along the pad's axis, off the grid, then a 45° jog onto the
//! first cell from which the net can go on. So do pads that are narrower than the pitch and
//! lie beside the centre of their cell. The search starts and ends at that cell; the
//! escape is added to the net's footprints and to its copper when a path uses it.

use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet, VecDeque},
};

use sigil_core::{Board, LayerId, NetId, Nm, Pad, Point, Track, drc::ClearanceIndex};

use super::congestion::PadBans;
use crate::{CellIdx, RoutingGrid, grid::NO_OWNER};

/// How far past the pad's copper an escape may go.
const REACH: Nm = 1_500_000;

/// Orders of the pads that are tried, with and without cells beside the pad's axis.
const ROUNDS: usize = 8;

/// A cell leads out of a pad only if at least this many free cells can be reached from it:
/// a few of them between the pads around it are no way out.
const WAY_OUT: usize = 100;

/// Steps of the fine search ([`detour`]) per grid cell, and how many points it may visit.
const FINE: Nm = 4;
const MAX_VISITS: usize = 60_000;
/// How far past the pad's copper a detour may go: in a row without room to spare every pin
/// has to jog 0.1–0.2 mm further out than the one before.
const DETOUR_REACH: Nm = 2_000_000;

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

/// Does a track that ends at the centre of `cell` end on the copper of `pad`? In the cell that
/// a pad narrower than the pitch lies in, it may end beside it.
pub(super) fn centre_on_copper(grid: &RoutingGrid, pad: &Pad, cell: CellIdx) -> bool {
    pad.shape.distance(pad.at, grid.center_of(cell).0) == 0.0
}

/// `neck`: the narrowest track that may be used here (see `RouteOptions::neck_width`).
pub(super) fn exits(grid: &RoutingGrid, board: &Board, bans: &PadBans, neck: Option<Nm>) -> Exits {
    let is_open = |net, c| open(grid, bans, net, c);
    let mut order: Vec<(usize, NetId)> = Vec::new();
    for (k, pad) in board.pads.iter().enumerate() {
        let Some(net) = pad.net else { continue };
        let leads_out = |&l: &LayerId| {
            let c = grid.cell_of(pad.at, l);
            centre_on_copper(grid, pad, c) && is_open(net, c)
        };
        if !pad.layers.iter().any(leads_out) {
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
                    if let Some(e) = escape(
                        grid,
                        &index,
                        pad,
                        net,
                        &widths(board, net, neck),
                        layer,
                        dir,
                        two_cells,
                        open,
                    ) {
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
    detours(grid, board, &mut index, &first, neck, &mut exits, is_open);
    exits.inner = (order.iter().map(|&(k, _)| k))
        .chain(exits.inner.into_keys())
        .filter(|k| !exits.escapes.contains_key(k))
        .map(|k| (k, inner_cells(grid, &board.pads[k], is_open)))
        .collect();
    exits
}

/// Track widths to try in an escape of `net`, the widest first: its own, the default one, and
/// with `neck` down to that in steps of 10 µm.
fn widths(board: &Board, net: NetId, neck: Option<Nm>) -> Vec<Nm> {
    let default = board.rules.track_width;
    let mut widths = vec![board.track_width_of(net)];
    let mut narrower = |w| {
        if widths.iter().all(|&o| w < o) {
            widths.push(w);
        }
    };
    narrower(default);
    if let Some(neck) = neck.filter(|&n| n > 0) {
        (1..)
            .map(|k| default - k * 10_000)
            .take_while(|&w| w > neck)
            .for_each(&mut narrower);
        narrower(neck);
    }
    widths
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

/// Can `net` get from `start` out of its own pad rings: to [`WAY_OUT`] free cells, or to one
/// where it may place a via?
fn open(grid: &RoutingGrid, bans: &PadBans, net: NetId, start: CellIdx) -> bool {
    let plane = grid.nx * grid.ny;
    let usable = |c: CellIdx| grid.passable(c, net.0) && bans.track_ok(net, c);
    if !usable(start) {
        return false;
    }
    let mut seen = HashSet::from([start]);
    let mut queue = VecDeque::from([start]);
    let mut free = 0;
    while let Some(c) = queue.pop_front() {
        let (x, y, l) = grid.coords(c);
        let via =
            bans.via_ok(net, c) && (0..grid.nl).any(|o| o != l && usable(c % plane + o * plane));
        free += (grid.owner[c as usize] == NO_OWNER) as usize;
        if via || free >= WAY_OUT {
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
/// an `open` cell and keeps every clearance on the real shapes, in the first of `widths` that
/// fits.
#[allow(clippy::too_many_arguments)]
fn escape(
    grid: &RoutingGrid,
    index: &ClearanceIndex,
    pad: &Pad,
    net: NetId,
    widths: &[Nm],
    layer: LayerId,
    (dx, dy): (Nm, Nm),
    two_cells: bool,
    open: impl Fn(CellIdx) -> bool,
) -> Option<Escape> {
    let p = pad.at;
    let half = pad.reach((dx, dy)).max(0);
    let (px, py, l) = grid.coords(grid.cell_of(p, layer));
    let steps = (half + REACH) / grid.pitch;
    for (width, k) in (widths.iter()).flat_map(|&w| (0..=steps).map(move |k| (w, k))) {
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

/// Ways out for the pads of `sealed` that got none so far, around corners ([`detour`]).
/// First the part they belong to is done again along its rows of pins, from each end. When
/// then the escapes of the nearest pads are in the way, those are searched again after it. The
/// second and further escapes of other pads may have to go.
fn detours(
    grid: &RoutingGrid,
    board: &Board,
    index: &mut ClearanceIndex,
    sealed: &[(usize, NetId)],
    neck: Option<Nm>,
    exits: &mut Exits,
    is_open: impl Fn(NetId, CellIdx) -> bool,
) {
    let mut left = sealed.to_vec();
    left.retain(|(k, _)| !exits.escapes.contains_key(k));
    if left.is_empty() {
        return;
    }
    // `side`: only to cells that are not further in this direction than the pad.
    let search = |index: &ClearanceIndex, (k, net): (usize, NetId), side: (Nm, Nm)| {
        let pad = &board.pads[k];
        let open = |c| {
            let (g, p) = (grid.center_of(c).0, pad.at);
            (g.x - p.x) * side.0 + (g.y - p.y) * side.1 <= 0 && is_open(net, c)
        };
        (pad.layers.iter())
            .find_map(|&l| detour(grid, index, pad, net, &widths(board, net, neck), l, open))
    };
    let insert = |index: &mut ClearanceIndex, e: &Escape| -> Vec<usize> {
        e.tracks.iter().map(|t| index.insert_track(t)).collect()
    };
    // The first escape of each pad, as it is in `index`.
    let mut placed: HashMap<usize, (Escape, Vec<usize>)> = HashMap::new();
    for (k, _) in sealed {
        if let Some(e) = exits.escapes.get(k).and_then(|e| e.first()) {
            placed.insert(*k, (e.clone(), insert(index, e)));
        }
    }
    for group in rows(board, sealed) {
        let open_in = |placed: &HashMap<usize, (Escape, Vec<usize>)>| {
            group
                .iter()
                .filter(|(k, _)| !placed.contains_key(k))
                .count()
        };
        // From each end of the row, and all jogs towards it.
        let b = |i: usize| board.pads[group[i.min(group.len() - 1)].0].at;
        let along_x = (b(0).y - b(1).y).abs() <= 1_000;
        for side in if along_x {
            [(1, 0), (-1, 0)]
        } else {
            [(0, 1), (0, -1)]
        } {
            let open = open_in(&placed);
            if open == 0 {
                break;
            }
            let mut before = Vec::new();
            for (k, _) in &group {
                if let Some((e, ids)) = placed.remove(k) {
                    ids.into_iter().for_each(|id| index.remove(id));
                    before.push((*k, e));
                }
            }
            let mut order = group.clone();
            order.sort_by_key(|&(k, _)| {
                let p = board.pads[k].at;
                (side.0 * p.x + side.1 * p.y, k)
            });
            for &p in &order {
                if let Some(e) = search(index, p, side) {
                    let ids = insert(index, &e);
                    placed.insert(p.0, (e, ids));
                }
            }
            if open_in(&placed) >= open {
                for (k, _) in &group {
                    if let Some((_, ids)) = placed.remove(k) {
                        ids.into_iter().for_each(|id| index.remove(id));
                    }
                }
                for (k, e) in before {
                    let ids = insert(index, &e);
                    placed.insert(k, (e, ids));
                }
            }
        }
    }
    left.retain(|(k, _)| !placed.contains_key(k));
    for pad in left {
        let at = board.pads[pad.0].at;
        let far = |k: usize| {
            let p = board.pads[k].at;
            (p.x - at.x).abs().max((p.y - at.y).abs())
        };
        let mut near: Vec<(usize, NetId)> = (sealed.iter().copied())
            .filter(|&(k, _)| k != pad.0 && placed.contains_key(&k) && far(k) <= 2 * REACH)
            .collect();
        near.sort_by_key(|&(k, _)| (far(k), k));
        let sets = [0, 1, 2, 4, 8].iter().filter(|&&n| n <= near.len());
        let one = near.get(1..2).unwrap_or_default();
        for moved in sets.map(|&n| &near[..n]).chain([one]) {
            let before: Vec<Escape> = moved.iter().map(|(k, _)| placed[k].0.clone()).collect();
            for (k, _) in moved {
                let (_, ids) = placed.remove(k).expect("only placed pads are moved");
                ids.into_iter().for_each(|id| index.remove(id));
            }
            let mut done = Vec::new();
            for &p in std::iter::once(&pad).chain(moved) {
                let Some(e) = search(index, p, (0, 0)) else {
                    break;
                };
                let ids = insert(index, &e);
                placed.insert(p.0, (e, ids));
                done.push(p.0);
            }
            if done.len() == moved.len() + 1 {
                break;
            }
            for k in done {
                let (_, ids) = placed.remove(&k).expect("just placed");
                ids.into_iter().for_each(|id| index.remove(id));
            }
            for ((k, _), e) in moved.iter().zip(before) {
                let ids = insert(index, &e);
                placed.insert(*k, (e, ids));
            }
        }
    }
    // The other escapes stay if they fit.
    for (k, _) in sealed {
        let Some((first, _)) = placed.get(k) else {
            continue;
        };
        let mut list = exits.escapes.remove(k).unwrap_or_default();
        list.retain(|e| e.cell != first.cell && e.tracks.iter().all(|t| index.track_fits(t)));
        list.insert(0, first.clone());
        exits.escapes.insert(*k, list);
    }
    for (_, ids) in placed.into_values() {
        ids.into_iter().for_each(|id| index.remove(id));
    }
}

/// `sealed` in rows (and columns) of pins.
fn rows(board: &Board, sealed: &[(usize, NetId)]) -> Vec<Vec<(usize, NetId)>> {
    let near = |a: usize, b: usize| {
        let (a, b) = (board.pads[a].at, board.pads[b].at);
        let (dx, dy) = ((a.x - b.x).abs(), (a.y - b.y).abs());
        dx.min(dy) <= 1_000 && dx.max(dy) <= REACH
    };
    let mut left = sealed.to_vec();
    let mut out = Vec::new();
    while let Some(first) = left.pop() {
        let mut group = vec![first];
        let mut i = 0;
        while i < group.len() {
            let a = group[i].0;
            let (mine, rest) = left.into_iter().partition(|&(b, _)| near(a, b));
            left = rest;
            group.extend::<Vec<_>>(mine);
            i += 1;
        }
        out.push(group);
    }
    out
}

/// The shortest way from the centre of `pad` to an `open` cell in steps of 1 / [`FINE`] of a
/// cell, along the axes and at 45°, with turns of at most 90°, that keeps every clearance on
/// the real shapes.
fn detour(
    grid: &RoutingGrid,
    index: &ClearanceIndex,
    pad: &Pad,
    net: NetId,
    widths: &[Nm],
    layer: LayerId,
    open: impl Fn(CellIdx) -> bool,
) -> Option<Escape> {
    const DIRS: [(Nm, Nm); 8] = [
        (1, 0),
        (1, 1),
        (0, 1),
        (-1, 1),
        (-1, 0),
        (-1, -1),
        (0, -1),
        (1, -1),
    ];
    let q = grid.pitch / FINE;
    let reach = (pad.max_reach() + DETOUR_REACH) / q;
    let at = |(x, y): (Nm, Nm)| Point::new(pad.at.x + x * q, pad.at.y + y * q);
    // Many steps end in each cell.
    let mut opened: HashMap<CellIdx, bool> = HashMap::new();
    let mut open = |c| *opened.entry(c).or_insert_with(|| open(c));
    for &width in widths {
        let fits = |start: Point, end: Point| {
            let t = Track {
                start,
                end,
                width,
                layer,
                net,
            };
            (index.track_fits(&t)).then_some(t)
        };
        // (point, direction it was entered in) → (cost, the state before it). Lengths in
        // tenths of a step; a turn costs a step, so that the way has few of them.
        type State = ((Nm, Nm), usize);
        let mut best: HashMap<State, (Nm, Option<State>)> = HashMap::new();
        let mut heap = BinaryHeap::new();
        for d in 0..8 {
            best.insert(((0, 0), d), (0, None));
            heap.push(Reverse((0, (0, 0), d)));
        }
        // Every step is asked for from up to eight directions.
        let mut free: HashMap<State, bool> = HashMap::new();
        let mut visits = 0;
        while let Some(Reverse((cost, p, d))) = heap.pop() {
            if cost > best[&(p, d)].0 {
                continue;
            }
            visits += 1;
            if visits > MAX_VISITS {
                break;
            }
            // Onto the centre of the cell here: straight, then at 45°.
            let here = at(p);
            let cell = grid.cell_of(here, layer);
            let g = grid.center_of(cell).0;
            let (dx, dy) = (g.x - here.x, g.y - here.y);
            let diag = dx.abs().min(dy.abs());
            let turn = Point::new(g.x - dx.signum() * diag, g.y - dy.signum() * diag);
            let ahead = dx * DIRS[d].0 + dy * DIRS[d].1 >= 0;
            if p != (0, 0) && ahead && open(cell) {
                if let (Some(a), Some(_)) = (fits(here, turn), fits(turn, g)) {
                    let mut points = vec![g, turn, here];
                    let mut state = best[&(p, d)].1;
                    while let Some(s) = state {
                        points.push(at(s.0));
                        state = best[&s].1;
                    }
                    points.reverse();
                    points.dedup();
                    let straight = |a: Point, b: Point, c: Point| {
                        let (u, v) = ((b.x - a.x, b.y - a.y), (c.x - b.x, c.y - b.y));
                        u.0 * v.1 == u.1 * v.0 && u.0 * v.0 + u.1 * v.1 > 0
                    };
                    let mut line: Vec<Point> = Vec::new();
                    for p in points {
                        if let [.., a, b] = line[..] {
                            if straight(a, b, p) {
                                line.pop();
                            }
                        }
                        line.push(p);
                    }
                    let tracks = line.windows(2).map(|w| Track {
                        start: w[0],
                        end: w[1],
                        ..a.clone()
                    });
                    return Some(Escape {
                        cell,
                        tracks: tracks.collect(),
                    });
                }
            }
            for turn in [0, 1, 7, 2, 6] {
                let nd = (d + turn) % 8;
                if p == (0, 0) && turn != 0 {
                    continue;
                }
                let (dx, dy) = DIRS[nd];
                let n = (p.0 + dx, p.1 + dy);
                if n.0.abs().max(n.1.abs()) > reach {
                    continue;
                }
                let step = if dx != 0 && dy != 0 { 14 } else { 10 };
                let c = cost + step + if turn == 0 { 0 } else { 10 };
                let seen = best.get(&(n, nd)).is_some_and(|b| b.0 <= c);
                let mut free = || {
                    let known = free.entry((p, nd));
                    *known.or_insert_with(|| fits(here, at(n)).is_some())
                };
                if !seen && free() {
                    best.insert((n, nd), (c, Some((p, d))));
                    heap.push(Reverse((c, n, nd)));
                }
            }
        }
    }
    None
}
