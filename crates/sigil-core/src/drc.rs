//! Geometric design-rule check and connectivity, on the real copper shapes.
//!
//! Deliberately independent of the router: it knows nothing about grids, footprints or
//! cells, so "0 conflicts" from the router can be checked against it. Shapes:
//!
//! * track = capsule (segment swept by a disc of `width / 2`),
//! * via = disc of `diameter / 2` on every layer in `from..=to`,
//! * pad = axis-aligned (rounded) rectangle or disc (as stored in [`Pad`]).
//!
//! Clearance between two items of different nets that share a layer must be at least
//! `max(clearance_of(a), clearance_of(b))`. Pad–pad pairs are not checked: they are
//! placement, not routing (and need typed rules like `smd_smd` we do not model yet).
//!
//! Connectivity: items of the same net that touch on a shared layer are joined
//! (vias and through-hole pads join layers). A net with pads in `k` separate groups has
//! `k − 1` unconnected connections.
//!
//! Distances are computed in `f64` from integer nanometres (exact enough at board scale:
//! < 1 nm error over 1 m).
//!
//! TODO(phase 1): board-edge clearance, hole-to-hole spacing, typed (smd_smd) clearances.

use crate::{
    board::{Board, LayerId, NetId, PadShape, Track, Via},
    geom::{Point, Rect},
    units::Nm,
};

/// Items of the same net closer than this are considered touching (rounding in file formats).
const TOUCH_TOL: f64 = 10.0;
/// A clearance gap may be short by this much before it is a violation.
const GAP_TOL: f64 = 1.0;
/// Spatial hash bucket size.
const BUCKET: Nm = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum ItemKind {
    Track,
    Via,
    Pad,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Violation {
    /// The two item kinds, ordered (`Track` < `Via` < `Pad`).
    pub kinds: (ItemKind, ItemKind),
    /// Lowest layer both items are on.
    pub layer: LayerId,
    /// Nets of the two items (`None` = pad without a net).
    pub nets: (Option<NetId>, Option<NetId>),
    /// Approximate location (centre of the overlap of the inflated bounding boxes).
    pub at: Point,
    /// Actual copper-to-copper gap; `<= 0` is a short.
    pub gap: Nm,
    pub required: Nm,
}

#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DrcReport {
    pub violations: Vec<Violation>,
    /// Missing connections over all nets (pad groups − 1 per net).
    pub unconnected: usize,
    /// Nets with at least one missing connection.
    pub incomplete_nets: Vec<NetId>,
}

impl DrcReport {
    pub fn is_clean(&self) -> bool {
        self.violations.is_empty() && self.unconnected == 0
    }

    /// Violations whose gap is `<= 0` (copper of two nets overlaps).
    pub fn shorts(&self) -> usize {
        self.violations.iter().filter(|v| v.gap <= 0).count()
    }
}

#[derive(Clone, Copy)]
enum Shape {
    /// Segment `a`–`b` swept by a disc of radius `r` (`a == b` is a disc).
    Capsule { a: Point, b: Point, r: f64 },
    /// `rect` grown by `r` with round corners (`r == 0`: plain rectangle).
    Rect { rect: Rect, r: f64 },
}

struct Item {
    kind: ItemKind,
    net: Option<NetId>,
    /// Bit `i` = on layer `i`.
    layers: u64,
    shape: Shape,
    bbox: Rect,
}

/// Run the DRC on everything currently on `board` (pads, tracks, vias).
pub fn check(board: &Board) -> DrcReport {
    let items = collect(board);
    let clearance = |n: Option<NetId>| match n {
        Some(n) => board.clearance_of(n),
        None => board.rules.clearance,
    };
    let max_clear = board
        .nets
        .iter()
        .map(|n| board.clearance_of(n.id))
        .chain([board.rules.clearance])
        .max()
        .unwrap_or(0);
    // Two items within `max_clear` of each other have overlapping inflated boxes.
    let half = max_clear / 2 + 1;
    let boxes: Vec<Rect> = items.iter().map(|i| i.bbox.inflate(half)).collect();

    let mut dsu = Dsu::new(items.len());
    let mut violations = Vec::new();
    for_each_candidate_pair(&boxes, |i, j| {
        let (a, b) = (&items[i], &items[j]);
        let shared = a.layers & b.layers;
        if shared == 0 {
            return;
        }
        if a.net.is_some() && a.net == b.net {
            if distance(a.shape, b.shape) <= TOUCH_TOL {
                dsu.union(i, j);
            }
            return;
        }
        if a.kind == ItemKind::Pad && b.kind == ItemKind::Pad {
            return;
        }
        let required = clearance(a.net).max(clearance(b.net));
        let gap = distance(a.shape, b.shape);
        if gap < required as f64 - GAP_TOL {
            let (mut a, mut b) = (a, b);
            if a.kind > b.kind {
                std::mem::swap(&mut a, &mut b);
            }
            let (bi, bj) = (&boxes[i], &boxes[j]);
            violations.push(Violation {
                kinds: (a.kind, b.kind),
                layer: LayerId(shared.trailing_zeros() as u8),
                nets: (a.net, b.net),
                at: Point::new(
                    (bi.min.x.max(bj.min.x) + bi.max.x.min(bj.max.x)) / 2,
                    (bi.min.y.max(bj.min.y) + bi.max.y.min(bj.max.y)) / 2,
                ),
                gap: gap.floor() as Nm,
                required,
            });
        }
    });

    // Connectivity: count distinct groups that contain a pad, per net.
    let mut groups: Vec<(NetId, usize)> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.kind == ItemKind::Pad)
        .filter_map(|(i, it)| Some((it.net?, dsu.find(i))))
        .collect();
    groups.sort_unstable();
    groups.dedup();
    let mut unconnected = 0;
    let mut incomplete_nets = Vec::new();
    for w in groups.chunk_by(|a, b| a.0 == b.0) {
        if w.len() > 1 {
            unconnected += w.len() - 1;
            incomplete_nets.push(w[0].0);
        }
    }

    violations.sort_by_key(|v| (v.layer, v.at.x, v.at.y));
    DrcReport {
        violations,
        unconnected,
        incomplete_nets,
    }
}

fn layer_bits(from: LayerId, to: LayerId) -> u64 {
    let (lo, hi) = (from.0.min(to.0), from.0.max(to.0));
    (lo..=hi).fold(0, |m, l| m | 1u64 << l)
}

fn collect(board: &Board) -> Vec<Item> {
    let mut items = Vec::with_capacity(board.pads.len() + board.tracks.len() + board.vias.len());
    for p in &board.pads {
        let shape = match p.shape {
            PadShape::Rect { .. } => Shape::Rect {
                rect: p.shape.bbox(p.at),
                r: 0.0,
            },
            PadShape::RoundRect { r, .. } => Shape::Rect {
                rect: p.shape.bbox(p.at).inflate(-r),
                r: r as f64,
            },
            PadShape::Circle { d } => Shape::Capsule {
                a: p.at,
                b: p.at,
                r: d as f64 / 2.0,
            },
        };
        items.push(Item {
            kind: ItemKind::Pad,
            net: p.net,
            layers: p.layers.iter().fold(0, |m, l| m | 1u64 << l.0),
            shape,
            bbox: p.shape.bbox(p.at),
        });
    }
    for t in &board.tracks {
        items.push(track_item(t));
    }
    items.extend(board.vias.iter().map(via_item));
    items
}

/// Calls `f(i, j)` (i < j) once for every pair of boxes that may overlap.
fn for_each_candidate_pair(boxes: &[Rect], mut f: impl FnMut(usize, usize)) {
    if boxes.is_empty() {
        return;
    }
    let min_x = boxes.iter().map(|b| b.min.x).min().unwrap();
    let min_y = boxes.iter().map(|b| b.min.y).min().unwrap();
    let max_x = boxes.iter().map(|b| b.max.x).max().unwrap();
    let max_y = boxes.iter().map(|b| b.max.y).max().unwrap();
    let nx = ((max_x - min_x) / BUCKET + 1) as usize;
    let ny = ((max_y - min_y) / BUCKET + 1) as usize;
    let span = |b: &Rect| {
        (
            ((b.min.x - min_x) / BUCKET) as usize,
            ((b.min.y - min_y) / BUCKET) as usize,
            ((b.max.x - min_x) / BUCKET) as usize,
            ((b.max.y - min_y) / BUCKET) as usize,
        )
    };
    let mut buckets: Vec<Vec<u32>> = vec![Vec::new(); nx * ny];
    for (i, b) in boxes.iter().enumerate() {
        let (x0, y0, x1, y1) = span(b);
        for y in y0..=y1 {
            for x in x0..=x1 {
                buckets[y * nx + x].push(i as u32);
            }
        }
    }
    for (bi, bucket) in buckets.iter().enumerate() {
        let (bx, by) = (bi % nx, bi / nx);
        for (k, &i) in bucket.iter().enumerate() {
            let (ix0, iy0, ..) = span(&boxes[i as usize]);
            for &j in &bucket[k + 1..] {
                let (a, b) = (&boxes[i as usize], &boxes[j as usize]);
                if a.min.x > b.max.x || b.min.x > a.max.x || a.min.y > b.max.y || b.min.y > a.max.y
                {
                    continue;
                }
                // Visit the pair only in the first bucket both boxes share.
                let (jx0, jy0, ..) = span(b);
                if ix0.max(jx0) != bx || iy0.max(jy0) != by {
                    continue;
                }
                let (i, j) = (i as usize, j as usize);
                f(i.min(j), i.max(j));
            }
        }
    }
}

// --- geometry -------------------------------------------------------------------------

fn distance(a: Shape, b: Shape) -> f64 {
    match (a, b) {
        (
            Shape::Capsule {
                a: a0,
                b: a1,
                r: ra,
            },
            Shape::Capsule {
                a: b0,
                b: b1,
                r: rb,
            },
        ) => seg_seg(a0, a1, b0, b1) - ra - rb,
        (Shape::Capsule { a, b, r }, Shape::Rect { rect, r: rr })
        | (Shape::Rect { rect, r: rr }, Shape::Capsule { a, b, r }) => {
            seg_rect(a, b, rect) - r - rr
        }
        (Shape::Rect { rect: p, r: rp }, Shape::Rect { rect: q, r: rq }) => {
            let dx = (p.min.x - q.max.x).max(q.min.x - p.max.x).max(0) as f64;
            let dy = (p.min.y - q.max.y).max(q.min.y - p.max.y).max(0) as f64;
            dx.hypot(dy) - rp - rq
        }
    }
}

fn point_seg(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
    let (px, py) = ((p.x - a.x) as f64, (p.y - a.y) as f64);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 {
        0.0
    } else {
        ((px * dx + py * dy) / len2).clamp(0.0, 1.0)
    };
    (px - t * dx).hypot(py - t * dy)
}

fn orient(a: Point, b: Point, c: Point) -> i128 {
    (b.x - a.x) as i128 * (c.y - a.y) as i128 - (b.y - a.y) as i128 * (c.x - a.x) as i128
}

/// Exact proper-or-touching intersection test.
fn segments_intersect(a: Point, b: Point, c: Point, d: Point) -> bool {
    let (o1, o2, o3, o4) = (
        orient(a, b, c),
        orient(a, b, d),
        orient(c, d, a),
        orient(c, d, b),
    );
    if o1.signum() * o2.signum() < 0 && o3.signum() * o4.signum() < 0 {
        return true;
    }
    let on = |p: Point, q: Point, r: Point| {
        r.x >= p.x.min(q.x) && r.x <= p.x.max(q.x) && r.y >= p.y.min(q.y) && r.y <= p.y.max(q.y)
    };
    (o1 == 0 && on(a, b, c))
        || (o2 == 0 && on(a, b, d))
        || (o3 == 0 && on(c, d, a))
        || (o4 == 0 && on(c, d, b))
}

fn seg_seg(a: Point, b: Point, c: Point, d: Point) -> f64 {
    if segments_intersect(a, b, c, d) {
        return 0.0;
    }
    point_seg(a, c, d)
        .min(point_seg(b, c, d))
        .min(point_seg(c, a, b))
        .min(point_seg(d, a, b))
}

fn seg_rect(a: Point, b: Point, r: Rect) -> f64 {
    let inside = |p: Point| p.x >= r.min.x && p.x <= r.max.x && p.y >= r.min.y && p.y <= r.max.y;
    if inside(a) || inside(b) {
        return 0.0;
    }
    let c = [
        r.min,
        Point::new(r.max.x, r.min.y),
        r.max,
        Point::new(r.min.x, r.max.y),
    ];
    (0..4)
        .map(|i| seg_seg(a, b, c[i], c[(i + 1) % 4]))
        .fold(f64::INFINITY, f64::min)
}

/// Clearance queries for copper that is being edited (e.g. a router's post-pass): an
/// index of the pads, tracks and vias of a board, to which tracks can be added and from
/// which they can be removed, and that answers "may this track go here?" with exactly the
/// distances and tolerances of [`check`]. Only items of *other* nets are obstacles.
pub struct ClearanceIndex<'a> {
    board: &'a Board,
    items: Vec<Option<Item>>,
    buckets: std::collections::HashMap<(Nm, Nm), Vec<u32>>,
    max_clear: Nm,
    /// Board edge as closed polygon edges.
    edges: Vec<(Point, Point)>,
}

impl<'a> ClearanceIndex<'a> {
    /// Index of everything on `board` (pads, tracks, vias).
    pub fn new(board: &'a Board) -> Self {
        let max_clear = board
            .nets
            .iter()
            .map(|n| board.clearance_of(n.id))
            .chain([board.rules.clearance])
            .max()
            .unwrap_or(0);
        let poly: Vec<Point> = if board.boundary.len() >= 3 {
            board.boundary.clone()
        } else {
            let o = board.outline;
            vec![
                o.min,
                Point::new(o.max.x, o.min.y),
                o.max,
                Point::new(o.min.x, o.max.y),
            ]
        };
        let edges = (0..poly.len())
            .map(|i| (poly[i], poly[(i + 1) % poly.len()]))
            .collect();
        let mut index = Self {
            board,
            items: Vec::new(),
            buckets: Default::default(),
            max_clear,
            edges,
        };
        for item in collect(board) {
            index.push(item);
        }
        index
    }

    fn push(&mut self, item: Item) -> usize {
        let id = self.items.len();
        for key in Self::keys(item.bbox) {
            self.buckets.entry(key).or_default().push(id as u32);
        }
        self.items.push(Some(item));
        id
    }

    fn keys(b: Rect) -> impl Iterator<Item = (Nm, Nm)> {
        let (x0, y0) = (b.min.x.div_euclid(BUCKET), b.min.y.div_euclid(BUCKET));
        let (x1, y1) = (b.max.x.div_euclid(BUCKET), b.max.y.div_euclid(BUCKET));
        (y0..=y1).flat_map(move |y| (x0..=x1).map(move |x| (x, y)))
    }

    /// Add a track; returns its id for [`Self::remove`].
    pub fn insert_track(&mut self, t: &Track) -> usize {
        self.push(track_item(t))
    }

    /// Add a via (on every layer it spans).
    pub fn insert_via(&mut self, v: &Via) -> usize {
        self.push(via_item(v))
    }

    /// Remove an item added by [`Self::insert_track`].
    pub fn remove(&mut self, id: usize) {
        if let Some(item) = self.items[id].take() {
            for key in Self::keys(item.bbox) {
                if let Some(v) = self.buckets.get_mut(&key) {
                    v.retain(|&i| i as usize != id);
                }
            }
        }
    }

    /// Indices (into `board.pads`) of the pads of `t`'s net on its layer that `t` touches,
    /// as the DRC's connectivity counts touching.
    pub fn own_pads_touched(&self, t: &Track) -> Vec<usize> {
        let item = track_item(t);
        let mut out = Vec::new();
        for key in Self::keys(item.bbox) {
            for &id in self.buckets.get(&key).into_iter().flatten() {
                let id = id as usize;
                // Pads are collected first: ids below the pad count are pads.
                if id >= self.board.pads.len() || out.contains(&id) {
                    continue;
                }
                let Some(o) = &self.items[id] else { continue };
                if o.net == Some(t.net)
                    && o.layers & item.layers != 0
                    && distance(item.shape, o.shape) <= TOUCH_TOL
                {
                    out.push(id);
                }
            }
        }
        out
    }

    /// Would `t` keep its clearance from every item of another net on its layer, and
    /// `clearance + width / 2` from the board edge (inside it)?
    pub fn track_fits(&self, t: &Track) -> bool {
        let item = track_item(t);
        let own = self.board.clearance_of(t.net);
        let r = t.width as f64 / 2.0;
        let inside = |p: Point| {
            if self.board.boundary.len() >= 3 {
                crate::geom::point_in_polygon(p, &self.board.boundary)
            } else {
                self.board.outline.contains(p)
            }
        };
        if !inside(t.start) || !inside(t.end) {
            return false;
        }
        if self
            .edges
            .iter()
            .any(|&(a, b)| seg_seg(t.start, t.end, a, b) - r < own as f64 - GAP_TOL)
        {
            return false;
        }
        let reach = item.bbox.inflate(self.max_clear + 1);
        let mut seen = std::collections::HashSet::new();
        for key in Self::keys(reach) {
            for &id in self.buckets.get(&key).into_iter().flatten() {
                if !seen.insert(id) {
                    continue;
                }
                let Some(o) = &self.items[id as usize] else {
                    continue;
                };
                if o.layers & item.layers == 0 || o.net == Some(t.net) {
                    continue;
                }
                let required = match o.net {
                    Some(n) => self.board.clearance_of(n),
                    None => self.board.rules.clearance,
                }
                .max(own);
                if distance(item.shape, o.shape) < required as f64 - GAP_TOL {
                    return false;
                }
            }
        }
        true
    }
}

fn via_item(v: &Via) -> Item {
    Item {
        kind: ItemKind::Via,
        net: Some(v.net),
        layers: layer_bits(v.from, v.to),
        shape: Shape::Capsule {
            a: v.at,
            b: v.at,
            r: v.diameter as f64 / 2.0,
        },
        bbox: Rect::from_center(v.at, 0, 0).inflate(v.diameter / 2 + 1),
    }
}

fn track_item(t: &Track) -> Item {
    Item {
        kind: ItemKind::Track,
        net: Some(t.net),
        layers: 1u64 << t.layer.0,
        shape: Shape::Capsule {
            a: t.start,
            b: t.end,
            r: t.width as f64 / 2.0,
        },
        bbox: Rect::new(
            Point::new(t.start.x.min(t.end.x), t.start.y.min(t.end.y)),
            Point::new(t.start.x.max(t.end.x), t.start.y.max(t.end.y)),
        )
        .inflate(t.width / 2 + 1),
    }
}

struct Dsu(Vec<usize>);

impl Dsu {
    fn new(n: usize) -> Self {
        Self((0..n).collect())
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.0[x] != x {
            self.0[x] = self.0[self.0[x]];
            x = self.0[x];
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a.max(b)] = a.min(b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        board::{Net, Pad, Track, Via},
        units::mm,
    };

    fn board() -> Board {
        let mut b = Board::with_signal_layers(
            Rect::new(Point::new(0, 0), Point::new(mm(20.0), mm(20.0))),
            2,
        );
        b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
        b.rules.clearance = mm(0.2);
        // Net A: pads at (2, 2) and (10, 2); net B: (2, 6) and (10, 6).
        for (x, y, net) in [(2.0, 2.0, 1), (10.0, 2.0, 1), (2.0, 6.0, 2), (10.0, 6.0, 2)] {
            b.pads.push(Pad {
                name: None,
                at: Point::new(mm(x), mm(y)),
                shape: PadShape::Rect {
                    w: mm(1.0),
                    h: mm(1.0),
                },
                layers: vec![LayerId(0)],
                net: Some(NetId(net)),
            });
        }
        b
    }

    fn track(net: u32, y0: f64, y1: f64, layer: u8) -> Track {
        Track {
            start: Point::new(mm(2.0), mm(y0)),
            end: Point::new(mm(10.0), mm(y1)),
            width: mm(0.2),
            layer: LayerId(layer),
            net: NetId(net),
        }
    }

    #[test]
    fn unrouted_board_reports_missing_connections() {
        let r = check(&board());
        assert!(r.violations.is_empty());
        assert_eq!(r.unconnected, 2);
        assert_eq!(r.incomplete_nets, vec![NetId(1), NetId(2)]);
    }

    #[test]
    fn clean_routes() {
        let mut b = board();
        b.tracks = vec![track(1, 2.0, 2.0, 0), track(2, 6.0, 6.0, 0)];
        let r = check(&b);
        assert!(r.is_clean(), "{r:?}");
    }

    #[test]
    fn crossing_tracks_short() {
        let mut b = board();
        b.tracks = vec![track(1, 2.0, 2.0, 0)];
        b.tracks.push(Track {
            start: Point::new(mm(2.0), mm(6.0)),
            end: Point::new(mm(6.0), mm(0.5)),
            ..track(2, 0.0, 0.0, 0)
        });
        b.tracks.push(Track {
            start: Point::new(mm(6.0), mm(0.5)),
            end: Point::new(mm(10.0), mm(6.0)),
            ..track(2, 0.0, 0.0, 0)
        });
        let r = check(&b);
        assert_eq!(r.unconnected, 0);
        assert_eq!(r.shorts(), 2, "{r:?}");
    }

    #[test]
    fn near_miss_is_a_clearance_violation_and_layers_separate() {
        let mut b = board();
        b.tracks = vec![track(1, 2.0, 2.0, 0)];
        // Gap 0.15 mm (< 0.2): 2.0 + 0.1 + 0.15 + 0.1 = 2.35.
        let mut t = track(2, 2.35, 2.35, 0);
        t.start.x = mm(4.0);
        t.end.x = mm(8.0);
        b.tracks.push(t.clone());
        let r = check(&b);
        assert_eq!(r.violations.len(), 1);
        let v = &r.violations[0];
        assert_eq!(v.required, mm(0.2));
        assert!((v.gap - mm(0.15)).abs() <= 1, "gap {}", v.gap);
        // Same track on the other layer: no conflict.
        t.layer = LayerId(1);
        b.tracks[1] = t;
        assert!(check(&b).violations.is_empty());
    }

    #[test]
    fn via_joins_layers_and_hits_other_nets_everywhere() {
        let mut b = board();
        // Net A: F.Cu stub → via → B.Cu → via → F.Cu stub.
        b.tracks = vec![
            Track {
                end: Point::new(mm(3.0), mm(2.0)),
                ..track(1, 2.0, 2.0, 0)
            },
            Track {
                start: Point::new(mm(3.0), mm(2.0)),
                end: Point::new(mm(9.0), mm(2.0)),
                ..track(1, 2.0, 2.0, 1)
            },
            Track {
                start: Point::new(mm(9.0), mm(2.0)),
                ..track(1, 2.0, 2.0, 0)
            },
        ];
        for x in [3.0, 9.0] {
            b.vias.push(Via {
                at: Point::new(mm(x), mm(2.0)),
                diameter: mm(0.6),
                drill: mm(0.3),
                from: LayerId(0),
                to: LayerId(1),
                net: NetId(1),
            });
        }
        let r = check(&b);
        assert!(r.violations.is_empty(), "{r:?}");
        assert_eq!(r.unconnected, 1, "only net B is open");
        // A B.Cu track of net B right over the via: violation on B.Cu.
        b.tracks.push(Track {
            start: Point::new(mm(9.0), mm(1.0)),
            end: Point::new(mm(9.0), mm(1.5)),
            ..track(2, 0.0, 0.0, 1)
        });
        let r = check(&b);
        assert_eq!(r.violations.len(), 1, "{r:?}");
        assert_eq!(r.violations[0].kinds, (ItemKind::Track, ItemKind::Via));
        assert_eq!(r.violations[0].layer, LayerId(1));
    }

    #[test]
    fn oval_pad_corners_are_round() {
        let mut b = board();
        // An oval 2.4 x 1.6 mm at (10, 10) and a 0.2 mm track passing its corner diagonally.
        let oval = PadShape::RoundRect {
            w: mm(2.4),
            h: mm(1.6),
            r: mm(0.8),
        };
        b.pads = vec![Pad {
            name: None,
            at: Point::new(mm(10.0), mm(10.0)),
            shape: oval,
            layers: vec![LayerId(0)],
            net: Some(NetId(1)),
        }];
        // Track centre line x + y = 22.2: 0.04 mm from the bbox corner (11.2, 10.8) after
        // half the width, but 0.37 mm from the round end (centre (10.4, 10), radius 0.8).
        b.tracks = vec![Track {
            start: Point::new(mm(11.0), mm(11.2)),
            end: Point::new(mm(11.6), mm(10.6)),
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(2),
        }];
        assert!(check(&b).violations.is_empty(), "round end keeps clearance");
        b.pads[0].shape = PadShape::Rect {
            w: mm(2.4),
            h: mm(1.6),
        };
        assert_eq!(check(&b).violations.len(), 1, "square corner does not");
    }

    #[test]
    fn geometry() {
        let p = Point::new;
        assert_eq!(seg_seg(p(0, 0), p(10, 0), p(5, -5), p(5, 5)), 0.0);
        assert_eq!(seg_seg(p(0, 0), p(10, 0), p(0, 3), p(10, 3)), 3.0);
        assert_eq!(seg_seg(p(0, 0), p(10, 0), p(13, 4), p(20, 4)), 5.0);
        let r = Rect::new(p(0, 0), p(10, 10));
        assert_eq!(seg_rect(p(-5, 5), p(15, 5), r), 0.0);
        assert_eq!(seg_rect(p(13, 14), p(20, 20), r), 5.0);
        assert_eq!(seg_rect(p(2, 2), p(3, 3), r), 0.0);
    }
}
