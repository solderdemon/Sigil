//! Routing only what is selected ([`RouteOptions::only`], ADR-0026).
//!
//! What a user sees of an open net are lines between the pieces that are not joined yet: a tree of
//! the shortest ones. The lines that end at a selected pad are routed, and no others. A line that ends
//! at a track is one of the pad that is nearest there, and one that ends at a plane is of no pad: whoever
//! selects a capacitor on the ground plane does not mean all of ground. The router knows nothing of that. It gets a board where the pieces that these lines join are a net, and every
//! other piece is a net of its own. Such a net is complete, so its copper is only in the way, like that
//! of any other net, and the search, the clean-up and the DRC need no exceptions.

use std::collections::{BTreeMap, HashMap, HashSet};

use sigil_core::{
    Board, Fill, Net, NetId, Point,
    drc::{Dsu, connected_groups},
    segment_distance,
};
use tracing::info;

use super::{
    options::{RouteOptions, RouteResult},
    plane_fills, unconnected,
};

pub(super) struct Selection {
    /// The board for the router.
    pub(super) board: Board,
    /// Connections to route.
    pub(super) connections: usize,
    /// The nets on `board` that they are in.
    wanted: HashSet<NetId>,
    /// Nets that are only on `board`, and what they are on the real one.
    real: HashMap<NetId, NetId>,
}

/// Copper of one net that is joined already.
#[derive(Default)]
struct Piece {
    /// Pads (as points), tracks and vias.
    lines: Vec<(Point, Point)>,
    /// Pads, and whether they are selected.
    pads: Vec<(Point, bool)>,
    /// Parts of planes: which of `board.planes`, and the part.
    parts: Vec<(usize, usize)>,
    /// It has a pad or the biggest part of a plane, so there is something to connect.
    counts: bool,
    /// Its label if the pours on signal layers join copper, too. The router does not rely on them
    /// (ADR-0017), but for the user there is nothing open between two pads in one.
    poured: usize,
}

impl Selection {
    /// What is open at the pads `only`, which are indices into `board.pads`.
    pub(super) fn new(board: &Board, only: &[usize], options: &RouteOptions) -> Self {
        let selected: HashSet<usize> = only.iter().copied().collect();
        let fills = plane_fills(board, options);
        let pours = Fill::all(board);
        // The fills are those of the planes on some of the layers, in the same order.
        let layers: HashSet<_> = fills.iter().map(|f| f.layer).collect();
        let of_plane: Vec<usize> = (0..pours.len())
            .filter(|&i| layers.contains(&board.planes[i].layer))
            .collect();
        let labels = connected_groups(board, &fills);
        let poured = connected_groups(board, &pours);
        let (pads, tracks) = (board.pads.len(), board.tracks.len());
        let copper = pads + tracks + board.vias.len();
        // Where the parts of each plane are in `poured`.
        let first_part: Vec<usize> = pours
            .iter()
            .scan(copper, |at, f| {
                let first = *at;
                *at += f.parts();
                Some(first)
            })
            .collect();

        let mut nets: BTreeMap<NetId, BTreeMap<usize, Piece>> = BTreeMap::new();
        for i in 0..copper {
            let (net, line) = if i < pads {
                let pad = &board.pads[i];
                let Some(net) = pad.net else { continue };
                (net, (pad.at, pad.at))
            } else if let Some(t) = board.tracks.get(i - pads) {
                (t.net, (t.start, t.end))
            } else {
                let via = &board.vias[i - pads - tracks];
                (via.net, (via.at, via.at))
            };
            let piece = nets.entry(net).or_default().entry(labels[i]).or_default();
            piece.lines.push(line);
            if i < pads {
                piece.counts = true;
                piece.pads.push((line.0, selected.contains(&i)));
            }
            piece.poured = poured[i];
        }
        // The piece of the biggest part of each plane that the router connects to.
        let mut main_piece: HashMap<usize, usize> = HashMap::new();
        let mut at = copper;
        for (fill, &plane) in fills.iter().zip(&of_plane) {
            for part in 0..fill.parts() {
                let pieces = nets.entry(fill.net).or_default();
                let piece = pieces.entry(labels[at]).or_default();
                piece.parts.push((plane, part));
                if fill.main_part() == Some(part) {
                    piece.counts = true;
                    main_piece.insert(plane, labels[at]);
                }
                piece.poured = poured[first_part[plane] + part];
                at += 1;
            }
        }

        let mut out = Self {
            board: board.clone(),
            connections: 0,
            wanted: HashSet::new(),
            real: HashMap::new(),
        };
        // The net of every piece on the new board, by its label, and by the label with the pours:
        // there it is that of a piece with something to route, if there is one.
        let mut net_of: HashMap<(NetId, usize), NetId> = HashMap::new();
        let mut net_of_pour: HashMap<(NetId, usize), NetId> = HashMap::new();
        let mut kept: HashSet<NetId> = HashSet::new();
        let mut next = board.nets.iter().map(|n| n.id.0).max().unwrap_or(0) + 1;
        for (&net, pieces) in &nets {
            let (keys, pieces): (Vec<usize>, Vec<&Piece>) = pieces.iter().unzip();
            if pieces.iter().filter(|p| p.counts).count() < 2 {
                continue; // Complete.
            }
            let lines = open_lines(board, &pours, &pieces);
            let mut joined = Dsu::new(pieces.len());
            let mut open = vec![false; pieces.len()];
            for (a, b) in lines.into_iter().filter(|l| l.2).map(|l| (l.0, l.1)) {
                joined.union(a, b);
                (open[a], open[b]) = (true, true);
                out.connections += 1;
            }
            // Pieces with something to route first.
            let mut order: Vec<usize> = (0..pieces.len()).collect();
            order.sort_by_key(|&k| !open[k]);
            let mut ids: HashMap<usize, NetId> = HashMap::new();
            for k in order {
                let id = *ids.entry(joined.find(k)).or_insert_with(|| {
                    if kept.insert(net) {
                        return net; // The first one keeps it.
                    }
                    let id = NetId(next);
                    next += 1;
                    let of = board.net(net).cloned();
                    out.board.nets.push(Net {
                        name: format!("{} #{}", of.as_ref().map_or("", |n| &n.name), id.0),
                        id,
                        ..of.unwrap_or_else(|| Net::new(id, ""))
                    });
                    out.real.insert(id, net);
                    id
                });
                if open[k] {
                    out.wanted.insert(id);
                }
                net_of.insert((net, keys[k]), id);
                net_of_pour.entry((net, pieces[k].poured)).or_insert(id);
            }
        }

        let new = |net: NetId, i: usize| net_of.get(&(net, labels[i])).copied().unwrap_or(net);
        for (i, pad) in out.board.pads.iter_mut().enumerate() {
            pad.net = pad.net.map(|n| new(n, i));
        }
        for (i, t) in out.board.tracks.iter_mut().enumerate() {
            t.net = new(t.net, pads + i);
        }
        for (i, v) in out.board.vias.iter_mut().enumerate() {
            v.net = new(v.net, pads + tracks + i);
        }
        for (i, plane) in out.board.planes.iter_mut().enumerate() {
            let id = match main_piece.get(&i) {
                Some(&label) => net_of.get(&(plane.net, label)),
                None => (pours[i].main_part())
                    .and_then(|p| net_of_pour.get(&(plane.net, poured[first_part[i] + p]))),
            };
            plane.net = id.copied().unwrap_or(plane.net);
        }
        info!(
            pads = only.len(),
            connections = out.connections,
            "only what is selected"
        );
        out
    }

    /// The nets with something to route.
    pub(super) fn open_nets(&self) -> Vec<NetId> {
        let mut nets: Vec<NetId> = self.wanted.iter().map(|&n| self.real(n)).collect();
        nets.sort_unstable();
        nets.dedup();
        nets
    }

    /// The net on the real board.
    fn real(&self, net: NetId) -> NetId {
        self.real.get(&net).copied().unwrap_or(net)
    }

    /// Make a result on [`Self::board`] one on the real board. Returns how many of the connections
    /// are still open.
    pub(super) fn finish(&self, out: &mut RouteResult) -> usize {
        // The router repairs planes and spokes that belong to nobody's selection. That stays only
        // where a pad would be cut off without it.
        let mut others: Vec<NetId> = (out.tracks.iter().map(|t| t.net))
            .chain(out.vias.iter().map(|v| v.net))
            .filter(|n| !self.wanted.contains(n))
            .collect();
        others.sort_unstable();
        others.dedup();
        let mut left = unconnected(&self.board, &out.tracks, &out.vias);
        for net in others {
            let (mut tracks, mut vias) = (out.tracks.clone(), out.vias.clone());
            tracks.retain(|t| t.net != net);
            vias.retain(|v| v.net != net);
            let without = unconnected(&self.board, &tracks, &vias);
            if without <= left {
                (out.tracks, out.vias, left) = (tracks, vias, without);
            }
        }
        let open = self.open(out);
        out.tracks.iter_mut().for_each(|t| t.net = self.real(t.net));
        out.vias.iter_mut().for_each(|v| v.net = self.real(v.net));
        let names = |nets: &[NetId]| {
            let nets = nets.iter().filter(|n| self.wanted.contains(n));
            let mut nets: Vec<NetId> = nets.map(|&n| self.real(n)).collect();
            nets.sort_unstable();
            nets.dedup();
            nets
        };
        (out.failed, out.routed) = (names(&out.failed), names(&out.routed));
        out.routed.retain(|n| !out.failed.contains(n));
        open
    }

    /// How many of the connections are missing with the copper of `res`.
    fn open(&self, res: &RouteResult) -> usize {
        let mut b = self.board.clone();
        res.apply(&mut b);
        let labels = connected_groups(&b, &Fill::all(&b));
        let mut pieces: HashMap<NetId, HashSet<usize>> = HashMap::new();
        for (pad, &label) in b.pads.iter().zip(&labels) {
            if let Some(net) = pad.net.filter(|n| self.wanted.contains(n)) {
                pieces.entry(net).or_default().insert(label);
            }
        }
        let open = pieces.values().map(|p| p.len() - 1).sum::<usize>();
        open.min(self.connections)
    }
}

/// The lines of a net that a user sees: pairs of `pieces` that a shortest tree joins, and whether a
/// selected pad is at one of the ends.
fn open_lines(board: &Board, pours: &[Fill], pieces: &[&Piece]) -> Vec<(usize, usize, bool)> {
    let mut joined = Dsu::new(pieces.len());
    let mut by_pour: HashMap<usize, usize> = HashMap::new();
    let nodes: Vec<usize> = (0..pieces.len()).filter(|&k| pieces[k].counts).collect();
    for &k in &nodes {
        joined.union(*by_pour.entry(pieces[k].poured).or_insert(k), k);
    }
    let mut lines = Vec::new();
    for (i, &a) in nodes.iter().enumerate() {
        for &b in &nodes[i + 1..] {
            if joined.find(a) != joined.find(b) {
                let line = Line::between(board, pours, pieces[a], pieces[b]);
                lines.push((line.length as i64, a, b, line.ends));
            }
        }
    }
    lines.sort_unstable_by_key(|&(length, a, b, _)| (length, a, b));
    let mut tree = Vec::new();
    for (_, a, b, ends) in lines {
        if joined.find(a) != joined.find(b) {
            joined.union(a, b);
            let wanted = pieces[a].is_selected_at(ends[0]) || pieces[b].is_selected_at(ends[1]);
            tree.push((a, b, wanted));
        }
    }
    tree
}

impl Piece {
    /// Is the pad nearest to this end of a line selected?
    fn is_selected_at(&self, end: Option<Point>) -> bool {
        let Some(end) = end else { return false };
        let nearest = (self.pads.iter())
            .min_by_key(|&&(at, selected)| (point_distance(at, end) as i64, !selected));
        nearest.is_some_and(|p| p.1)
    }
}

/// The shortest line between two pieces, seen from above.
struct Line {
    length: f64,
    /// Where it ends on either of them; `None` in the copper of a plane.
    ends: [Option<Point>; 2],
}

impl Line {
    fn between(board: &Board, pours: &[Fill], a: &Piece, b: &Piece) -> Self {
        let mut best = Self {
            length: f64::INFINITY,
            ends: [None; 2],
        };
        let mut take = |length: f64, ends| {
            if length < best.length {
                best = Self { length, ends };
            }
        };
        for &(p, q) in &a.lines {
            for &(r, s) in &b.lines {
                if segment_distance(p, q, r, s) == 0.0 {
                    // They cross on two layers.
                    take(0.0, [Some(p), Some(r)]);
                }
                for end in [p, q] {
                    let to = nearest_on(end, r, s);
                    take(point_distance(end, to), [Some(end), Some(to)]);
                }
                for end in [r, s] {
                    let to = nearest_on(end, p, q);
                    take(point_distance(end, to), [Some(to), Some(end)]);
                }
            }
        }
        let edge = |plane: usize| {
            let o = &board.planes[plane].outline;
            (0..o.len()).map(move |i| (o[i], o[(i + 1) % o.len()]))
        };
        for (from, to, first) in [(a, b, false), (b, a, true)] {
            for &(plane, part) in &from.parts {
                for end in to.lines.iter().flat_map(|&(p, q)| [p, q]) {
                    let inside = pours[plane].part_at(end) == Some(part);
                    let length = edge(plane)
                        .map(|(r, s)| segment_distance(end, end, r, s))
                        .fold(f64::INFINITY, f64::min);
                    let ends = if first {
                        [Some(end), None]
                    } else {
                        [None, Some(end)]
                    };
                    take(if inside { 0.0 } else { length }, ends);
                }
            }
        }
        for &(p, _) in &a.parts {
            for &(q, _) in &b.parts {
                for (r, s) in edge(p) {
                    for (t, u) in edge(q) {
                        take(segment_distance(r, s, t, u), [None; 2]);
                    }
                }
            }
        }
        best
    }
}

fn point_distance(a: Point, b: Point) -> f64 {
    ((a.x - b.x) as f64).hypot((a.y - b.y) as f64)
}

/// The point of the segment `a`–`b` that is nearest to `p`.
fn nearest_on(p: Point, a: Point, b: Point) -> Point {
    let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
    let len2 = dx * dx + dy * dy;
    if len2 == 0.0 {
        return a;
    }
    let along = ((p.x - a.x) as f64 * dx + (p.y - a.y) as f64 * dy) / len2;
    let t = along.clamp(0.0, 1.0);
    Point::new(a.x + (t * dx).round() as i64, a.y + (t * dy).round() as i64)
}
