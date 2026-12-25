//! Pre-pass: differential pairs laid as two tracks side by side (ADR-0022).
//!
//! The router connects one net at a time and does not know that two of them belong together.
//! So the pairs ([`intent::pairs`]) are laid first, on the board without other tracks: a pad of
//! each net close together make a *port*, and between two ports runs one centre line with a track
//! on either side of it. It is found by A* on a lattice with turns of 45° and then split in two. The
//! router takes the result as copper that was there before (ADR-0008) and connects what is left.
//!
//! Where the pads are too crowded to be left side by side, the pair starts a little further out (a
//! *free* end), and the router connects the pads to it.
//!
//! Where the pair changes layers, two vias lie side by side, square to its way. Pairs that find no way
//! are tried again before the others. What still does not fit is left to the router like any net.

use std::{
    cell::Cell,
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
};

use sigil_core::{
    Board, LayerId, NetId, NetRole, Nm, Pad, PadShape, Point, Track, Via, ViaSize,
    drc::{self, ClearanceIndex, IssueKind},
    intent, mm, point_segment_distance,
};
use tracing::debug;

use crate::smooth::{len, merge_collinear, not_acute, octilinear};

const DIRECTIONS: [(i64, i64); 8] = [
    (1, 0),
    (1, 1),
    (0, 1),
    (-1, 1),
    (-1, 0),
    (-1, -1),
    (0, -1),
    (1, -1),
];
/// Searches are given up after this many states.
const MAX_STATES: usize = 60_000;
/// And all searches together after this many.
const ALL_STATES: usize = 1_200_000;
/// An end is open if this many states can be reached from it.
const PROBE: usize = 300;
/// The same before a long search from the other end.
const PROBE_BACK: usize = 5_000;
/// How much the distance left counts: more than 1 finds a way sooner, not always the shortest.
const GREED: f64 = 1.3;
/// Rounds of [`trim`].
const MAX_TRIMS: usize = 30;
/// Orders of the pairs that are tried.
const ORDERS: usize = 6;
/// Cost of a free end, for each nanometre from its port.
const FREE: f64 = 3.0;
/// Cost of a change of layers, in steps.
const CHANGE: f64 = 40.0;
/// Cost of a turn by 45°, in steps.
const TURN: f64 = 2.0;
/// From this many steps on, the end is tried directly.
const NEAR: f64 = 8.0;

/// Pads of a port are no further apart than this.
fn max_port() -> Nm {
    mm(4.0)
}

/// A pad of each net, close together.
#[derive(Clone, Copy, Debug)]
struct Port {
    p: usize,
    n: usize,
    mid: Point,
}

/// A port with the direction in which the pair leaves it.
struct Exit {
    layer: LayerId,
    dir: usize,
    /// On which side of the way out the first net is.
    side: i64,
    /// Where the centre line starts, and the ways there from the two pads.
    start: Point,
    leads: [Vec<Point>; 2],
    /// How far a free end is from its port, vias included; 0 if the leads are there.
    away: f64,
}

/// Why there is no centre line.
enum Failed {
    /// Everything that can be reached has been searched.
    Closed,
    /// Given up.
    TooFar,
}

/// The centre line on one layer. Between two legs are the vias.
struct Leg {
    layer: LayerId,
    pts: Vec<Point>,
}

/// New copper.
#[derive(Clone, Debug, Default)]
pub struct Laid {
    pub tracks: Vec<Track>,
    pub vias: Vec<Via>,
    /// Pads at the free ends, only for the router: it has to connect them.
    pub ends: Vec<Pad>,
}

impl Laid {
    fn length(&self) -> f64 {
        self.tracks.iter().map(|t| len(t.start, t.end)).sum()
    }

    /// All but the copper of these nets.
    pub fn without(&self, nets: &HashSet<NetId>) -> Laid {
        let tracks = self.tracks.iter().filter(|t| !nets.contains(&t.net));
        let vias = self.vias.iter().filter(|v| !nets.contains(&v.net));
        let ends = self.ends.iter();
        let ends = ends.filter(|p| p.net.is_none_or(|n| !nets.contains(&n)));
        Laid {
            tracks: tracks.cloned().collect(),
            vias: vias.cloned().collect(),
            ends: ends.cloned().collect(),
        }
    }

    pub fn extend(&mut self, other: Laid) {
        self.tracks.extend(other.tracks);
        self.vias.extend(other.vias);
        self.ends.extend(other.ends);
    }
}

/// Lay the differential pairs of `board` whose nets have no copper yet, except those in `skip`.
pub fn lay(board: &Board, skip: &HashSet<NetId>) -> Laid {
    let is_pair = |n: NetId| {
        board
            .net(n)
            .is_some_and(|n| n.role == NetRole::Differential)
    };
    let bare = |n: NetId| {
        !skip.contains(&n)
            && !board.tracks.iter().any(|t| t.net == n)
            && !board.vias.iter().any(|v| v.net == n)
    };
    let mut pairs: Vec<Task> = intent::pairs(board)
        .into_iter()
        .filter(|&(p, n)| is_pair(p) && is_pair(n) && bare(p) && bare(n))
        .map(|pair| (pair, sections(&ports(board, pair))))
        .filter(|(_, sections)| !sections.is_empty())
        .collect();
    // Short ones have the least choice.
    let reach = |s: &[(Port, Port)]| s.iter().map(|(a, b)| len(a.mid, b.mid)).sum::<f64>();
    pairs.sort_by(|a, b| reach(&a.1).total_cmp(&reach(&b.1)).then(a.0.cmp(&b.0)));
    let budget = Cell::new(ALL_STATES);
    let mut best: Option<(f64, Laid)> = None;
    // What a pair misses with no other in its way.
    let mut alone: HashMap<(NetId, NetId), f64> = HashMap::new();
    for order in 0..ORDERS {
        let (laid, missed) = lay_in_order(board, &pairs, &budget);
        let total: f64 = missed.iter().sum();
        if best.as_ref().is_none_or(|b| total < b.0) {
            best = Some((total, laid));
        }
        let mut blocked = Vec::new();
        for (i, &m) in missed.iter().enumerate().filter(|m| *m.1 > 0.0) {
            let least = *alone.entry(pairs[i].0).or_insert_with(|| match i {
                0 => m,
                _ => lay_in_order(board, &pairs[i..=i], &budget).1[0],
            });
            if m > least {
                blocked.push(i);
            }
        }
        let left = budget.get();
        debug!(order, total, blocked = blocked.len(), left, "pairs laid");
        // Those with others in their way go first, if there is enough left for all of them.
        if blocked.is_empty()
            || blocked.iter().copied().eq(0..blocked.len())
            || left < ALL_STATES / 2
        {
            break;
        }
        let first: Vec<Task> = blocked.iter().map(|&i| pairs[i].clone()).collect();
        let mut i = 0;
        pairs.retain(|_| (!blocked.contains(&i), i += 1).0);
        pairs.splice(0..0, first);
    }
    best.map(|b| b.1).unwrap_or_default()
}

/// The nets in `some` with the other halves of their pairs.
pub fn both<'a>(board: &Board, some: impl Iterator<Item = &'a NetId>) -> HashSet<NetId> {
    let some: HashSet<NetId> = some.copied().collect();
    let pairs = intent::pairs(board).into_iter();
    pairs
        .filter(|(p, n)| some.contains(p) || some.contains(n))
        .flat_map(|(p, n)| [p, n])
        .collect()
}

/// Nets of the pairs in `laid` that are too close to the copper in `other`.
pub fn hit_by(board: &Board, laid: &Laid, other: &Laid) -> HashSet<NetId> {
    let mut bare = board.clone();
    bare.tracks.clear();
    bare.vias.clear();
    bare.pads.clear();
    let nets: HashSet<NetId> = laid.tracks.iter().map(|t| t.net).collect();
    let hit = nets.iter().filter(|&&net| {
        let mut one = bare.clone();
        let tracks = laid.tracks.iter().filter(|t| t.net == net);
        one.tracks.extend(tracks.cloned());
        let vias = laid.vias.iter().filter(|v| v.net == net);
        one.vias.extend(vias.cloned());
        one.pads
            .extend(laid.ends.iter().filter(|p| p.net == Some(net)).cloned());
        let index = ClearanceIndex::new(&one);
        other.tracks.iter().any(|t| !index.track_fits(t))
            || other
                .vias
                .iter()
                .any(|v| !index.via_fits(v, one.vias.iter()))
    });
    both(board, hit)
}

/// Cut off what hangs in the air after the router has joined the pads of the pairs to free ends: it
/// may have joined a track somewhere along its way. `laid` is all copper of these nets.
pub fn trim(board: &Board, laid: &mut Laid) {
    // Each round may bare the end of the next track.
    for _ in 0..MAX_TRIMS {
        let mut b = board.clone();
        b.tracks.extend(laid.tracks.iter().cloned());
        b.vias.extend(laid.vias.iter().cloned());
        let issues = drc::check(&b).issues;
        let loose = |net: NetId, at: Point, kind: IssueKind| {
            let same = |i: &&drc::Issue| i.kind == kind && i.net == Some(net) && i.at == at;
            issues.iter().any(|i| same(&i))
        };
        let before = (laid.tracks.len(), laid.vias.len());
        let mut cut = false;
        let first = board.tracks.len();
        let mut k = 0;
        laid.tracks.retain_mut(|t| {
            k += 1;
            // A piece shorter than it is wide touches others with its side.
            let short = len(t.start, t.end) < t.width as f64;
            let own = first + k - 1;
            let hangs =
                |p| loose(t.net, p, IssueKind::DanglingTrack) || (short && !joined(&b, own, p));
            let (at_start, at_end) = (hangs(t.start), hangs(t.end));
            if !at_start && !at_end {
                return true;
            }
            if at_start && at_end {
                return false;
            }
            // Back to the joint next to the loose end.
            let (keep, from) = if at_end {
                (t.start, t.end)
            } else {
                (t.end, t.start)
            };
            match last_joint(&b, own, keep, from) {
                Some(p) if p != from && p != keep => {
                    cut = true;
                    (t.start, t.end) = if at_end { (keep, p) } else { (p, keep) };
                    true
                }
                Some(p) => p == from,
                None => false,
            }
        });
        laid.vias
            .retain(|v| !loose(v.net, v.at, IssueKind::UselessVia));
        if !cut && before == (laid.tracks.len(), laid.vias.len()) {
            break;
        }
    }
}

/// Is the end `p` of track `own` on other copper of its net, not only next to it?
fn joined(board: &Board, own: usize, p: Point) -> bool {
    let t = &board.tracks[own];
    let track = |(i, o): (usize, &Track)| {
        i != own
            && o.net == t.net
            && o.layer == t.layer
            && point_segment_distance(p, o.start, o.end) < 1_000.0
    };
    let via = |v: &Via| v.net == t.net && len(v.at, p) < v.diameter as f64 / 2.0;
    let pad = |d: &Pad| {
        d.net == Some(t.net) && d.layers.contains(&t.layer) && d.shape.distance(d.at, p) <= 0.0
    };
    board.tracks.iter().enumerate().any(track)
        || board.vias.iter().any(via)
        || board.pads.iter().any(pad)
}

/// The point on track `own` of `board`, seen from `loose` to `keep`, where other copper of its net
/// joins it first.
fn last_joint(board: &Board, own: usize, keep: Point, loose: Point) -> Option<Point> {
    let t = &board.tracks[own];
    let l = len(keep, loose);
    let (x, y) = ((loose.x - keep.x) as f64 / l, (loose.y - keep.y) as f64 / l);
    let reach = t.width as f64 / 2.0;
    let mut joints: Vec<(f64, Point)> = Vec::new();
    let mut add = |p: Point, within: f64| {
        if point_segment_distance(p, keep, loose) < within {
            let along = (p.x - keep.x) as f64 * x + (p.y - keep.y) as f64 * y;
            joints.push((along.clamp(0.0, l), p));
        }
    };
    for (i, o) in board.tracks.iter().enumerate() {
        if i != own && o.net == t.net && o.layer == t.layer {
            add(o.start, reach);
            add(o.end, reach);
        }
    }
    for v in board.vias.iter().filter(|v| v.net == t.net) {
        add(v.at, reach.max(v.diameter as f64 / 2.0));
    }
    for p in board.pads.iter().filter(|p| p.net == Some(t.net)) {
        if p.layers.contains(&t.layer) {
            add(p.at, reach);
        }
    }
    let (along, p) = joints.into_iter().max_by(|a, b| a.0.total_cmp(&b.0))?;
    if point_segment_distance(p, keep, loose) < 2.0 {
        return Some(p);
    }
    let on = |a: Nm, d: f64| a + (d * along).round() as Nm;
    Some(Point::new(on(keep.x, x), on(keep.y, y)))
}

/// Lay the pairs one after the other. Also returns for each the distance between ports that
/// are not joined.
fn lay_in_order(board: &Board, pairs: &[Task], budget: &Cell<usize>) -> (Laid, Vec<f64>) {
    let (mut laid, mut missed) = (Laid::default(), vec![0.0; pairs.len()]);
    for (i, (pair, sections)) in pairs.iter().enumerate() {
        let mut now = board.clone();
        now.tracks.extend(laid.tracks.iter().cloned());
        now.vias.extend(laid.vias.iter().cloned());
        let own = Section::new(&now, *pair);
        let mut index = ClearanceIndex::new(&now);
        let mut new = Laid::default();
        for &(a, b) in sections {
            let distance = len(a.mid, b.mid);
            let net = board.net(pair.0).map_or("", |n| n.name.as_str());
            let mm = sigil_core::to_mm(distance as Nm);
            match own.lay(&index, &new.vias, a, b, budget) {
                Ok(part) => {
                    for t in &part.tracks {
                        index.insert_track(t);
                    }
                    for v in &part.vias {
                        index.insert_via(v);
                    }
                    debug!(net, mm, vias = part.vias.len(), "pair laid");
                    new.extend(part);
                }
                Err(why) => {
                    debug!(net, mm, why, "pair not laid");
                    if why != SHORT {
                        missed[i] += distance;
                    }
                }
            }
        }
        laid.extend(new);
    }
    (laid, missed)
}

/// Pads of the two nets next to each other, the closest first, each pad once.
fn ports(board: &Board, (p, n): (NetId, NetId)) -> Vec<Port> {
    let of = |net| {
        let pads = board.pads.iter().enumerate();
        pads.filter(move |(_, d)| d.net == Some(net))
            .map(|(i, _)| i)
    };
    let mut near: Vec<(Nm, usize, usize)> = Vec::new();
    for i in of(p) {
        for j in of(n) {
            let (a, b) = (&board.pads[i], &board.pads[j]);
            let d = len(a.at, b.at) as Nm;
            if d > 0 && d <= max_port() && a.layers.iter().any(|l| b.layers.contains(l)) {
                near.push((d, i, j));
            }
        }
    }
    near.sort_unstable();
    let mut out: Vec<Port> = Vec::new();
    for (_, p, n) in near {
        if out.iter().all(|o| o.p != p && o.n != n) {
            let (a, b) = (board.pads[p].at, board.pads[n].at);
            let mid = Point::new((a.x + b.x) / 2, (a.y + b.y) / 2);
            out.push(Port { p, n, mid });
        }
    }
    out
}

/// A shortest spanning tree over the ports.
fn sections(ports: &[Port]) -> Vec<(Port, Port)> {
    let mut out = Vec::new();
    let mut done: Vec<Port> = ports.iter().take(1).copied().collect();
    let mut left: Vec<Port> = ports.iter().skip(1).copied().collect();
    while !left.is_empty() {
        let mut best = (f64::INFINITY, 0, 0);
        for (i, a) in done.iter().enumerate() {
            for (j, b) in left.iter().enumerate() {
                let d = len(a.mid, b.mid);
                if d < best.0 {
                    best = (d, i, j);
                }
            }
        }
        let b = left.swap_remove(best.2);
        out.push((done[best.1], b));
        done.push(b);
    }
    out
}

/// A pair with the sections to lay.
type Task = ((NetId, NetId), Vec<(Port, Port)>);

/// Ports next to each other: nothing to run side by side.
const SHORT: &str = "short";

/// What the sections of one pair have in common.
struct Section<'a> {
    board: &'a Board,
    nets: [NetId; 2],
    width: Nm,
    /// From the centre line to the middle of each track.
    off: Nm,
    step: Nm,
    via: ViaSize,
    /// From the centre line to the vias.
    via_off: Nm,
}

impl<'a> Section<'a> {
    fn new(board: &'a Board, (p, n): (NetId, NetId)) -> Self {
        let width = board.track_width_of(p).max(board.track_width_of(n));
        let gap = board.clearance_of(p).max(board.clearance_of(n));
        let (a, b) = (board.via_of(p), board.via_of(n));
        let via = if a.diameter >= b.diameter { a } else { b };
        let via_pitch = (via.diameter + gap).max(via.drill + board.rules.hole_to_hole);
        // Some nanometres more than needed: the corners are rounded to whole ones.
        let off = (width + gap) / 2 + 5;
        Self {
            board,
            nets: [p, n],
            width,
            off,
            step: off.max(mm(0.1)),
            via,
            via_off: (via_pitch / 2 + 5).max(off),
        }
    }

    fn track(&self, net: usize, layer: LayerId, start: Point, end: Point) -> Track {
        Track {
            start,
            end,
            width: self.width,
            layer,
            net: self.nets[net],
        }
    }

    fn end(&self, net: usize, at: Point, layer: LayerId) -> Pad {
        Pad {
            name: None,
            at,
            shape: PadShape::Circle { d: self.width },
            layers: vec![layer],
            net: Some(self.nets[net]),
            drill: None,
            clearance: None,
        }
    }

    fn via(&self, net: usize, at: Point) -> Via {
        Via {
            at,
            diameter: self.via.diameter,
            drill: self.via.drill,
            from: LayerId(0),
            to: LayerId(self.board.copper_layer_count() as u8 - 1),
            net: self.nets[net],
        }
    }

    /// The copper of both nets from port `a` to port `b`, the shortest there is. `vias` are those
    /// of the pair itself so far.
    fn lay(
        &self,
        index: &ClearanceIndex,
        vias: &[Via],
        a: Port,
        b: Port,
        budget: &Cell<usize>,
    ) -> Result<Laid, &'static str> {
        if len(a.mid, b.mid) < 8.0 * self.step as f64 {
            return Err(SHORT);
        }
        let (from, to) = (self.exits(index, a), self.exits(index, b));
        let direct = self.lay_between(index, vias, &from, &to, budget);
        if direct.is_some() {
            return direct.ok_or("");
        }
        let near = |port: Port, other: Port, exits: Vec<Exit>| {
            self.with_free_ends(index, vias, port, other, exits, budget)
        };
        let (from, to) = (near(a, b, from), near(b, a, to));
        let free = self.lay_between(index, vias, &from, &to, budget);
        free.ok_or("no way between the ports")
    }

    /// The shortest way from one of the exits `from` to one of `to`.
    fn lay_between(
        &self,
        index: &ClearanceIndex,
        vias: &[Via],
        from: &[Exit],
        to: &[Exit],
        budget: &Cell<usize>,
    ) -> Option<Laid> {
        let mut best: Option<(f64, Laid)> = None;
        for side in [1, -1] {
            // Seen along the way, the first net has to stay on its side.
            let starts: Vec<&Exit> = from.iter().filter(|e| e.side == side).collect();
            let goals: Vec<&Exit> = to.iter().filter(|e| e.side == -side).collect();
            // From the other end first, only to see whether it is closed.
            let back = self.centre_line(index, vias, &goals, &starts, PROBE_BACK, budget);
            if matches!(back, Err(Failed::Closed)) {
                continue;
            }
            let found = self.centre_line(index, vias, &starts, &goals, MAX_STATES, budget);
            let Ok((s, t, legs)) = found else {
                continue;
            };
            let Some(laid) = self.split(index, s, t, &legs) else {
                debug!("centre line does not split");
                continue;
            };
            let changes = laid.vias.len() as f64 * CHANGE * self.step as f64;
            let cost = laid.length() + changes + FREE * (s.away + t.away);
            if best.as_ref().is_none_or(|b| cost < b.0) {
                best = Some((cost, laid));
            }
        }
        best.map(|b| b.1)
    }

    /// The open ones of `exits`, and free ends as close to the port as there are open ones.
    fn with_free_ends(
        &self,
        index: &ClearanceIndex,
        vias: &[Via],
        port: Port,
        other: Port,
        exits: Vec<Exit>,
        budget: &Cell<usize>,
    ) -> Vec<Exit> {
        let distance = len(port.mid, other.mid);
        // Anything on the other side will do as a goal.
        let goals = self.free_ends(other, 0.0);
        let open = |e: &Exit| {
            let goals: Vec<&Exit> = goals.iter().filter(|g| g.side == -e.side).collect();
            let found = self.centre_line(index, vias, &[e], &goals, PROBE, budget);
            !matches!(found, Err(Failed::Closed))
        };
        let mut out: Vec<Exit> = exits.into_iter().filter(|e| open(e)).collect();
        for away in [0.7, 1.0, 1.5, 2.0, 3.0, 4.0].map(|x| mm(x) as f64) {
            if away > 0.25 * distance {
                break;
            }
            let free = self.free_ends(port, away).into_iter();
            let free: Vec<Exit> = free.filter(|e| open(e)).collect();
            if !free.is_empty() {
                out.extend(free);
                break;
            }
        }
        out
    }

    /// Ends without leads in all directions around a port.
    fn free_ends(&self, port: Port, away: f64) -> Vec<Exit> {
        let [a, b] = [port.p, port.n].map(|i| &self.board.pads[i]);
        let (px, py) = ((a.at.x - b.at.x) as f64, (a.at.y - b.at.y) as f64);
        let mut out = Vec::new();
        for layer in (0..self.board.copper_layer_count() as u8).map(LayerId) {
            if self.board.is_plane_layer(layer) {
                continue;
            }
            // The router adds the vias.
            let there = a.layers.contains(&layer) && b.layers.contains(&layer);
            let vias = if there {
                0.0
            } else {
                CHANGE * self.step as f64
            };
            for dir in 0..8 {
                let (x, y) = unit(dir);
                let left = (x * py - y * px) / px.hypot(py);
                for side in [1, -1] {
                    // One pad behind the other: either may be on the left.
                    if left * side as f64 > -0.1 {
                        out.push(Exit {
                            layer,
                            dir,
                            side,
                            start: ahead(port.mid, dir, away),
                            leads: [Vec::new(), Vec::new()],
                            away: away + vias / FREE,
                        });
                    }
                }
            }
        }
        out
    }

    /// Where the two vias go when the pair changes layers at `p` on its way in direction `dir`.
    fn via_places(&self, p: Point, dir: usize, side: i64) -> [Point; 2] {
        // At 45° from the track to the via.
        let (x, y) = unit(dir);
        let out = (self.via_off - self.off) as f64;
        [side, -side].map(|s| {
            let left = (s * self.via_off) as f64;
            Point::new(
                p.x + (x * out - y * left).round() as Nm,
                p.y + (y * out + x * left).round() as Nm,
            )
        })
    }

    /// The two ways out of a port, square to the line between its pads.
    fn exits(&self, index: &ClearanceIndex, port: Port) -> Vec<Exit> {
        let [a, b] = [port.p, port.n].map(|i| &self.board.pads[i].layers);
        let both = a.iter().filter(|l| b.contains(l));
        both.filter(|&&l| !self.board.is_plane_layer(l))
            .flat_map(|&l| self.exits_on(index, port, l))
            .collect()
    }

    fn exits_on(&self, index: &ClearanceIndex, port: Port, layer: LayerId) -> Vec<Exit> {
        let pads = [port.p, port.n].map(|i| self.board.pads[i].at);
        let (ux, uy) = (pads[1].x - pads[0].x, pads[1].y - pads[0].y);
        let across = |&d: &usize| {
            let (x, y) = unit(d);
            (x * ux as f64 + y * uy as f64).abs() < 0.39 * (ux as f64).hypot(uy as f64)
        };
        let mut out = Vec::new();
        for dir in (0..8).filter(across) {
            let (x, y) = unit(dir);
            let (px, py) = (
                (pads[0].x - port.mid.x) as f64,
                (pads[0].y - port.mid.y) as f64,
            );
            let side = if x * py - y * px > 0.0 { 1 } else { -1 };
            // As far out as the tracks need at 45° to come together, or further.
            let spread = (px.hypot(py) - self.off as f64).abs();
            let exit = (0..12).find_map(|k| {
                let start = ahead(port.mid, dir, spread + k as f64 * mm(0.15) as f64);
                let ways = [side, -side].map(|s| octilinear(aside(start, dir, s, self.off), start));
                let ends = ways.map(|w| w[0][0]);
                let next = ends.map(|e| ahead(e, dir, self.step as f64));
                let lead = |i: usize| {
                    let ways = octilinear(pads[i], ends[i]).into_iter();
                    let fits = |w: &Vec<Point>| {
                        let mut parts = w.windows(2);
                        w.len() >= 2
                            && not_acute(w[w.len() - 2], ends[i], next[i])
                            && parts.all(|s| {
                                let t = self.track(i, layer, s[0], s[1]);
                                index.track_fits(&t) && index.pad_entry_ok(&t)
                            })
                    };
                    ways.into_iter().find(fits)
                };
                Some(Exit {
                    layer,
                    dir,
                    side,
                    start,
                    leads: [lead(0)?, lead(1)?],
                    away: 0.0,
                })
            });
            out.extend(exit);
        }
        out
    }

    /// The shortest centre line from one of the exits `from` to one of `to`, all with the first net
    /// on the same side. A* over (start, point, direction, layer).
    fn centre_line<'e>(
        &self,
        index: &ClearanceIndex,
        vias: &[Via],
        from: &[&'e Exit],
        to: &[&'e Exit],
        most: usize,
        budget: &Cell<usize>,
    ) -> Result<(&'e Exit, &'e Exit, Vec<Leg>), Failed> {
        let side = from.first().ok_or(Failed::Closed)?.side;
        // Both tracks, by `more` longer at each end: a mitre at 45° reaches that much further.
        let fit = |a: Point, b: Point, layer: LayerId, more: f64| {
            let l = len(a, b);
            let (x, y) = ((b.x - a.x) as f64 / l, (b.y - a.y) as f64 / l);
            let moved = |p: Point, along: f64, left: f64| {
                Point::new(
                    p.x + (x * along - y * left).round() as Nm,
                    p.y + (y * along + x * left).round() as Nm,
                )
            };
            [side, -side].iter().enumerate().all(|(i, side)| {
                let left = (side * self.off) as f64;
                let (a, b) = (moved(a, -more, left), moved(b, more, left));
                index.track_fits(&self.track(i, layer, a, b))
            })
        };
        let wide = |a: Point, b: Point, l: LayerId| fit(a, b, l, 0.42 * self.off as f64);
        // Two vias for a change at `a`: the same for all layers.
        let mut places_fit: HashMap<(Point, usize), bool> = HashMap::new();
        let mut vias_fit = |a: Point, dir: usize| {
            *places_fit.entry((a, dir)).or_insert_with(|| {
                let places = self.via_places(a, dir, side);
                (0..2).all(|i| {
                    let others = self.board.vias.iter().chain(vias);
                    index.via_fits(&self.via(i, places[i]), others)
                })
            })
        };
        // From the tracks at `a` to the vias, and from there back to the tracks at `b`.
        let change = |a: Point, b: Point, dir: usize, [old, new]: [LayerId; 2]| {
            let places = self.via_places(a, dir, side);
            [side, -side].iter().enumerate().all(|(i, &side)| {
                let ends = [a, b].map(|p| aside(p, dir, side, self.off));
                index.track_fits(&self.track(i, old, ends[0], places[i]))
                    && index.track_fits(&self.track(i, new, places[i], ends[1]))
            })
        };
        let step = self.step as f64;
        // Straight at both ends, so that the leads meet the tracks.
        let ahead_of = |e: &Exit| ahead(e.start, e.dir, step);
        let firsts: Vec<(&'e Exit, Point)> = from
            .iter()
            .map(|&e| (e, ahead_of(e)))
            .filter(|&(e, p)| fit(e.start, p, e.layer, 0.0))
            .collect();
        // Seen inwards, as the pair arrives. A probe takes any goal: it only needs a direction.
        let goals: Vec<(&'e Exit, Point)> = to
            .iter()
            .map(|&e| (e, ahead_of(e)))
            .filter(|&(e, p)| most < MAX_STATES || fit(p, e.start, e.layer, 0.0))
            .collect();
        if firsts.is_empty() || goals.is_empty() {
            return Err(Failed::Closed);
        }
        let at = |s: usize, (x, y): (i32, i32)| {
            let first = firsts[s].1;
            Point::new(
                first.x + x as i64 * self.step,
                first.y + y as i64 * self.step,
            )
        };
        let layers: Vec<LayerId> = (0..self.board.copper_layer_count() as u8)
            .map(LayerId)
            .filter(|&l| !self.board.is_plane_layer(l))
            .collect();
        let least = |p: Point, l: LayerId| {
            let to = goals.iter().map(|(e, goal)| {
                octile(p, *goal) + FREE * e.away + if l == e.layer { 0.0 } else { CHANGE * step }
            });
            GREED * to.fold(f64::INFINITY, f64::min)
        };
        type State = (usize, (i32, i32), usize, LayerId);
        let mut cost: HashMap<State, (f64, Option<State>)> = HashMap::new();
        let mut heap: BinaryHeap<Reverse<(u64, State)>> = BinaryHeap::new();
        for (i, (e, first)) in firsts.iter().enumerate() {
            let start: State = (i, (0, 0), e.dir, e.layer);
            let g = FREE * e.away;
            cost.insert(start, (g, None));
            heap.push(Reverse(((g + least(*first, e.layer)) as u64, start)));
        }
        let mut done: HashSet<State> = HashSet::new();
        while let Some(Reverse((_, state))) = heap.pop() {
            if !done.insert(state) {
                continue;
            }
            if done.len() > most || budget.get() == 0 {
                return Err(Failed::TooFar);
            }
            budget.set(budget.get() - 1);
            let (source, cell, dir, layer) = state;
            let here = at(source, cell);
            let (g, parent) = cost[&state];
            let arrival = goals.iter().find_map(|&(e, goal)| {
                if layer != e.layer || octile(here, goal) > NEAR * step {
                    return None;
                }
                let end = ending(here, dir, goal, (e.dir + 4) % 8, step)?;
                let clear = end.windows(2).all(|w| wide(w[0], w[1], layer));
                clear.then_some((e, end))
            });
            if let Some((to, end)) = arrival {
                let from = firsts[source].0;
                let mut pts = vec![to.start];
                pts.extend(end.iter().rev());
                let mut legs = vec![Leg { layer, pts }];
                let mut back = parent;
                while let Some(s) = back {
                    if legs[legs.len() - 1].layer != s.3 {
                        legs.push(Leg {
                            layer: s.3,
                            pts: Vec::new(),
                        });
                    }
                    let k = legs.len() - 1;
                    legs[k].pts.push(at(s.0, s.1));
                    back = cost[&s].1;
                }
                let k = legs.len() - 1;
                legs[k].pts.push(from.start);
                legs.reverse();
                for leg in &mut legs {
                    leg.pts.reverse();
                }
                return Ok((from, to, legs));
            }
            let mut reach = |next: State, more: f64, ok: &dyn Fn(Point) -> bool| {
                let there = at(next.0, next.1);
                let g = g + len(here, there) + more * step;
                if done.contains(&next) || cost.get(&next).is_some_and(|c| c.0 <= g) || !ok(there) {
                    return;
                }
                cost.insert(next, (g, Some(state)));
                heap.push(Reverse(((g + least(there, next.3)) as u64, next)));
            };
            // Straight before and after two vias: a track that turns there is too close to the
            // via of the other.
            let changed = parent.is_some_and(|p| p.3 != layer);
            let turns: &[usize] = if changed { &[0] } else { &[0, 1, 7] };
            for turn in turns {
                let d = (dir + turn) % 8;
                let (dx, dy) = DIRECTIONS[d];
                let next = (source, (cell.0 + dx as i32, cell.1 + dy as i32), d, layer);
                let more = if *turn == 0 { 0.0 } else { TURN };
                reach(next, more, &|there| wide(here, there, layer));
            }
            let straight = parent.is_none_or(|p| p.2 == dir && p.3 == layer);
            if layers.len() > 1 && straight && vias_fit(here, dir) {
                let (dx, dy) = DIRECTIONS[dir];
                let room = 2.0 * (self.via_off - self.off) as f64;
                let k = (room / (step * (dx as f64).hypot(dy as f64)))
                    .ceil()
                    .max(1.0) as i32;
                let cell = (cell.0 + k * dx as i32, cell.1 + k * dy as i32);
                for &l in layers.iter().filter(|&&l| l != layer) {
                    let ok = |there| change(here, there, dir, [layer, l]);
                    reach((source, cell, dir, l), CHANGE, &ok);
                }
            }
        }
        Err(Failed::Closed)
    }

    /// The copper along a centre line, with the leads; `None` if it does not fit.
    fn split(&self, index: &ClearanceIndex, from: &Exit, to: &Exit, legs: &[Leg]) -> Option<Laid> {
        let sides = [from.side, -from.side];
        // Between leg `k` and the next.
        let changes: Vec<[Point; 2]> = legs[..legs.len() - 1]
            .iter()
            .map(|leg| {
                let n = leg.pts.len();
                let dir = direction(leg.pts[n - 2], leg.pts[n - 1]);
                self.via_places(leg.pts[n - 1], dir, from.side)
            })
            .collect();
        let mut out = Laid::default();
        for (i, side) in sides.into_iter().enumerate() {
            for (k, leg) in legs.iter().enumerate() {
                let mut pts = match k {
                    0 => from.leads[i].clone(),
                    _ => vec![changes[k - 1][i]],
                };
                pts.extend(beside(&merge_collinear(&leg.pts), side * self.off));
                match changes.get(k) {
                    Some(at) => pts.push(at[i]),
                    None => pts.extend(to.leads[i].iter().rev()),
                }
                let pts = merge_collinear(&pts);
                for w in pts.windows(2) {
                    let t = self.track(i, leg.layer, w[0], w[1]);
                    if !index.track_fits(&t) {
                        debug!(leg = k, legs = legs.len(), ?t, "track does not fit");
                        return None;
                    }
                    out.tracks.push(t);
                }
            }
            for (exit, leg, first) in [(from, &legs[0], true), (to, &legs[legs.len() - 1], false)] {
                if exit.away > 0.0 {
                    let line = beside(&merge_collinear(&leg.pts), side * self.off);
                    let at = if first { line[0] } else { line[line.len() - 1] };
                    out.ends.push(self.end(i, at, leg.layer));
                }
            }
            out.vias.extend(changes.iter().map(|c| self.via(i, c[i])));
        }
        // Against each other: the index does not have them yet.
        let mut one = self.board.clone();
        one.pads.clear();
        one.tracks.clone_from(&out.tracks);
        one.tracks.retain(|t| t.net == self.nets[0]);
        one.vias.clone_from(&out.vias);
        one.vias.retain(|v| v.net == self.nets[0]);
        let first = ClearanceIndex::new(&one);
        let second = |n: NetId| n == self.nets[1];
        let mut tracks = out.tracks.iter().filter(|t| second(t.net));
        let mut vias = out.vias.iter().filter(|v| second(v.net));
        let clear =
            tracks.all(|t| first.track_fits(t)) && vias.all(|v| first.via_fits(v, one.vias.iter()));
        if !clear {
            debug!(legs = legs.len(), "tracks of the pair too close");
        }
        clear.then_some(out)
    }
}

/// The direction of a line at a multiple of 45°.
fn direction(a: Point, b: Point) -> usize {
    let d = ((b.x - a.x).signum(), (b.y - a.y).signum());
    DIRECTIONS.iter().position(|&x| x == d).unwrap_or(0)
}

fn unit(dir: usize) -> (f64, f64) {
    let (x, y) = DIRECTIONS[dir];
    let l = (x as f64).hypot(y as f64);
    (x as f64 / l, y as f64 / l)
}

/// `by` further in a direction, as long along an axis as along the other at 45°.
fn ahead(p: Point, dir: usize, by: f64) -> Point {
    let (dx, dy) = DIRECTIONS[dir];
    let k = (by / (dx as f64).hypot(dy as f64)).ceil() as i64;
    Point::new(p.x + dx * k, p.y + dy * k)
}

/// The point `off` to the left (`side` 1) or right (-1) of `p`, looking in a direction.
fn aside(p: Point, dir: usize, side: i64, off: Nm) -> Point {
    let (x, y) = unit(dir);
    let k = (side * off) as f64;
    Point::new(p.x + (-y * k).round() as Nm, p.y + (x * k).round() as Nm)
}

/// The line `off` to the left of `line` (right if negative), corners mitred.
fn beside(line: &[Point], off: Nm) -> Vec<Point> {
    let dir = |a: Point, b: Point| {
        let l = len(a, b);
        ((b.x - a.x) as f64 / l, (b.y - a.y) as f64 / l)
    };
    let n = line.len();
    (0..n)
        .map(|i| {
            let before = dir(line[i.max(1) - 1], line[i.max(1)]);
            let after = dir(line[i.min(n - 2)], line[i.min(n - 2) + 1]);
            // The sum of the two normals, as long as the mitre needs.
            let (x, y) = (-before.1 - after.1, before.0 + after.0);
            let k = off as f64 / (1.0 + before.0 * after.0 + before.1 * after.1);
            Point::new(
                line[i].x + (x * k).round() as Nm,
                line[i].y + (y * k).round() as Nm,
            )
        })
        .collect()
}

/// Length of the shortest 45° connection.
fn octile(a: Point, b: Point) -> f64 {
    let (dx, dy) = ((b.x - a.x).abs() as f64, (b.y - a.y).abs() as f64);
    dx.max(dy) + (std::f64::consts::SQRT_2 - 1.0) * dx.min(dy)
}

/// From `a`, where the way runs in direction `dir`, to `b` and on in direction `arrive`, without a
/// turn of more than 45° or a piece too short to be split.
fn ending(a: Point, dir: usize, b: Point, arrive: usize, step: f64) -> Option<Vec<Point>> {
    if a == b {
        let turn = (arrive + 8 - dir) % 8;
        return matches!(turn, 0 | 1 | 7).then(|| vec![a]);
    }
    octilinear(a, b).into_iter().find(|w| {
        let mut last = unit(dir);
        let mut turns = w.windows(2).map(|s| {
            let l = len(s[0], s[1]);
            let d = ((s[1].x - s[0].x) as f64 / l, (s[1].y - s[0].y) as f64 / l);
            let ok = last.0 * d.0 + last.1 * d.1 > 0.7 && l >= 0.85 * step;
            last = d;
            ok
        });
        let ok = turns.all(|ok| ok);
        let on = unit(arrive);
        ok && last.0 * on.0 + last.1 * on.1 > 0.7
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_core::{Net, Rect};

    fn p(x: f64, y: f64) -> Point {
        Point::new(mm(x), mm(y))
    }

    fn pad(x: f64, y: f64, net: Option<u32>) -> Pad {
        Pad {
            name: None,
            at: p(x, y),
            shape: PadShape::Rect {
                w: mm(0.6),
                h: mm(0.6),
            },
            layers: vec![LayerId(0)],
            net: net.map(NetId),
            drill: None,
            clearance: None,
        }
    }

    fn board(pads: Vec<Pad>) -> Board {
        let area = Rect::new(Point::new(0, 0), p(40.0, 30.0));
        let mut b = Board::with_signal_layers(area, 2);
        b.nets = vec![Net::new(NetId(1), "USB_D+"), Net::new(NetId(2), "USB_D-")];
        for (id, role) in intent::guess(&b) {
            b.nets[id.0 as usize - 1].role = role;
        }
        b.pads = pads;
        b
    }

    /// Lay the pairs, check them and return how much of their length runs side by side.
    fn coupled(mut b: Board) -> f64 {
        let laid = lay(&b, &HashSet::new());
        (b.tracks, b.vias) = (laid.tracks, laid.vias);
        let r = drc::check(&b);
        assert!(r.is_clean() && r.issues.is_empty(), "{r:?}");
        let s = intent::pair_stats(&b);
        assert_eq!(s.pairs, 1);
        s.coupled as f64 / s.length as f64
    }

    #[test]
    fn a_pair_runs_side_by_side() {
        let b = board(vec![
            pad(5.0, 10.0, Some(1)),
            pad(5.0, 11.2, Some(2)),
            pad(30.0, 18.0, Some(1)),
            pad(30.0, 19.2, Some(2)),
        ]);
        assert!(coupled(b) > 0.9);
    }

    #[test]
    fn a_pair_goes_around_an_obstacle() {
        let mut pads = vec![
            pad(5.0, 10.0, Some(1)),
            pad(5.0, 11.2, Some(2)),
            pad(30.0, 10.0, Some(1)),
            pad(30.0, 11.2, Some(2)),
        ];
        pads.extend((0..12).map(|i| pad(17.0, 6.0 + i as f64 * 0.7, None)));
        assert!(coupled(board(pads)) > 0.85);
    }

    /// The nets lie the other way round at the far end: the pair has to come in from behind.
    #[test]
    fn swapped_ends_do_not_cross() {
        let b = board(vec![
            pad(5.0, 10.0, Some(1)),
            pad(5.0, 11.2, Some(2)),
            pad(30.0, 11.2, Some(1)),
            pad(30.0, 10.0, Some(2)),
        ]);
        assert!(coupled(b) > 0.8);
    }

    #[test]
    fn a_pair_changes_layers_side_by_side() {
        let mut b = board(vec![
            pad(5.0, 10.0, Some(1)),
            pad(5.0, 11.2, Some(2)),
            pad(30.0, 14.0, Some(1)),
            pad(30.0, 15.2, Some(2)),
        ]);
        for p in &mut b.pads[2..] {
            p.layers = vec![LayerId(1)];
        }
        assert_eq!(lay(&b, &HashSet::new()).vias.len(), 2);
        assert!(coupled(b) > 0.85);
    }

    /// The pair passes so close to a pocket of pads that the net inside cannot get out.
    #[test]
    fn a_pair_moves_out_of_the_way() {
        let mut pads = vec![
            pad(5.0, 10.0, Some(1)),
            pad(5.0, 11.2, Some(2)),
            pad(30.0, 10.0, Some(1)),
            pad(30.0, 11.2, Some(2)),
            pad(17.0, 13.2, Some(3)),
            pad(17.0, 25.0, Some(3)),
        ];
        let wall = (0..12).filter(|i| *i != 6).map(|i| 12.8 + i as f64 * 0.7);
        pads.extend(wall.map(|x| pad(x, 11.7, None)));
        pads.extend((0..4).flat_map(|i| {
            let y = 12.4 + i as f64 * 0.6;
            [pad(16.0, y, None), pad(18.0, y, None)]
        }));
        pads.extend([16.6, 17.2, 17.4].map(|x| pad(x, 14.2, None)));
        let mut b = board(pads);
        b.layers.truncate(1);
        b.nets.push(Net::new(NetId(3), "INSIDE"));

        let laid = lay(&b, &HashSet::new());
        let mut router = crate::Router::new(crate::CpuSolver::default(), Default::default());
        let out = pollster::block_on(router.route(&b)).unwrap();
        b.tracks = out.tracks;
        b.vias = out.vias;
        let r = drc::check(&b);
        assert!(r.is_clean(), "{r:?}");
        let s = intent::pair_stats(&b);
        assert!(s.coupled as f64 > 0.7 * s.length as f64, "{s:?}");
        let track = |t: &Track| (t.net, t.start, t.end);
        let stays = |t: &Track| b.tracks.iter().any(|o| track(o) == track(t));
        assert!(!laid.tracks.iter().all(stays), "the pair was in the way");
    }

    /// The router has joined the first net in the middle of its last track.
    #[test]
    fn loose_ends_are_cut_off() {
        let mut b = board(vec![pad(5.0, 10.0, Some(1)), pad(20.0, 14.0, Some(1))]);
        let track = |a: Point, b: Point| Track {
            start: a,
            end: b,
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(1),
        };
        let mut laid = Laid {
            tracks: vec![
                track(p(5.0, 10.0), p(25.0, 10.0)),
                track(p(25.0, 10.0), p(30.0, 15.0)),
            ],
            ..Laid::default()
        };
        let lead = track(p(20.0, 10.0), p(20.0, 14.0));
        laid.tracks.push(lead.clone());
        trim(&b, &mut laid);
        assert_eq!(laid.tracks, [track(p(5.0, 10.0), p(20.0, 10.0)), lead]);
        b.tracks = laid.tracks;
        assert!(drc::check(&b).is_clean());
    }

    #[test]
    fn a_plain_net_is_no_pair() {
        let mut b = board(vec![
            pad(5.0, 10.0, Some(1)),
            pad(5.0, 11.2, Some(2)),
            pad(30.0, 10.0, Some(1)),
            pad(30.0, 11.2, Some(2)),
        ]);
        b.nets.iter_mut().for_each(|n| n.role = NetRole::Signal);
        assert!(lay(&b, &HashSet::new()).tracks.is_empty());
    }
}
