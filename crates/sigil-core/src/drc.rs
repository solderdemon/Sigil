//! Geometric design-rule check and connectivity, on the real copper shapes.
//!
//! Deliberately independent of the router: it knows nothing about grids, footprints or
//! cells, so "0 conflicts" from the router can be checked against it. Shapes:
//!
//! * track = capsule (segment swept by a disc of `width / 2`),
//! * via = disc of `diameter / 2` on every layer in `from..=to`,
//! * pad = axis-aligned (rounded) rectangle, disc or polygon (as stored in [`Pad`]).
//!
//! Clearance between two items of different nets that share a layer must be at least
//! `max(clearance_of(a), clearance_of(b))`. Pad–pad pairs are not checked: they are
//! placement, not routing (and need typed rules like `smd_smd` we do not model yet).
//!
//! Connectivity: items of the same net that touch on a shared layer are joined
//! (vias and through-hole pads join layers). A net with pads in `k` separate groups has
//! `k − 1` unconnected connections.
//!
//! Planes ([`crate::Plane`]) join what touches the same part of their real fill, which flows around
//! copper of other nets and may be cut into several parts ([`Fill`]).
//!
//! Distances are computed in `f64` from integer nanometres (exact enough at board scale:
//! < 1 nm error over 1 m).
//!
//! Manufacturing and quality checks ([`Issue`]), on routed copper only (pads are placement):
//!
//! * errors (they make [`DrcReport::is_clean`] false): copper too close to the board edge
//!   or to a keep-out area (or inside it),
//!   via drills too close together or to the holes of through-hole pads (where the input
//!   gives pad drills), via rings too thin, track ends that touch nothing of
//!   their net (antenna stubs), and *weak connections* — same-net copper that only grazes
//!   (the centre line of the thinner item does not reach the other's copper) where that
//!   graze is the only link between two parts of a net;
//! * warnings: vias that join fewer than two layers, tracks of a net meeting at an acute
//!   angle (acid traps) outside pads, at an end or where a track ends in the middle of another,
//!   pads with too few thermal spokes ([`crate::thermal`]), via drills overlapping small SMD pads
//!   of their own net, and tracks whose copper overhangs the pad they end in.
//!
//! Pad drills come from `.kicad_pcb` only; a DSN carries none, so pad-hole spacing is not
//! checked on DSN boards. Typed (`smd_smd`) clearances stay out on purpose: they are
//! pad-to-pad, i.e. placement (see ADR-0007, update).

use crate::{
    board::{Board, LayerId, NetId, Pad, PadShape, Track, Via},
    geom::{
        Point, Rect, point_in_polygon, point_segment_distance as point_seg,
        segment_distance as seg_seg,
    },
    plane::Fill,
    thermal::{Live, MIN_SPOKES, thermals},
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

/// A manufacturing or quality problem that is not a copper-to-copper clearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum IssueKind {
    /// Track or via copper closer than `edge_clearance` to the board edge or a cut-out,
    /// or outside the board.
    EdgeClearance,
    /// A via drill closer than `hole_to_hole` (wall to wall) to another via drill or to the
    /// hole of a through-hole pad (when its drill is known), any nets.
    HoleSpacing,
    /// Track or via in a keep-out area, or closer to it than the default clearance.
    Keepout,
    /// Via ring `(diameter - drill) / 2` below `min_annular_ring`.
    AnnularRing,
    /// A track end that touches nothing of its net: an antenna stub.
    DanglingTrack,
    /// The only link between two parts of a net is a graze, not a real overlap.
    WeakConnection,
    /// A via that joins copper on fewer than two layers (warning).
    UselessVia,
    /// Two tracks of a net meeting at less than 90° outside a pad (warning).
    AcuteAngle,
    /// A pad joined to a plane of its net by fewer thermal spokes than it should: other
    /// copper is in the way of the rest (warning; an error in KiCad).
    StarvedThermal,
    /// A via drill overlapping a small SMD pad of its own net (warning: solder wicking).
    ViaInPad,
    /// A track ending in a pad of its net whose copper overhangs the pad there (warning).
    /// `measured` is the overhang, `required` 0.
    PadEntry,
}

impl IssueKind {
    /// Errors make a board unclean; warnings are reported only.
    pub fn is_error(self) -> bool {
        !matches!(
            self,
            IssueKind::UselessVia
                | IssueKind::AcuteAngle
                | IssueKind::StarvedThermal
                | IssueKind::ViaInPad
                | IssueKind::PadEntry
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Issue {
    pub kind: IssueKind,
    /// Layer, where the issue is on one.
    pub layer: Option<LayerId>,
    pub net: Option<NetId>,
    pub at: Point,
    /// The measured value (gap, ring, angle in milli-degrees for acute angles; 0 if none).
    pub measured: Nm,
    /// The limit it fails (0 if none).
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
    /// Manufacturing / quality issues (errors and warnings, see [`IssueKind::is_error`]).
    #[cfg_attr(feature = "serde", serde(default))]
    pub issues: Vec<Issue>,
}

impl DrcReport {
    /// No clearance violations, nothing unconnected and no error-level issues.
    pub fn is_clean(&self) -> bool {
        self.violations.is_empty() && self.unconnected == 0 && self.errors() == 0
    }

    /// Error-level issues.
    pub fn errors(&self) -> usize {
        self.issues.iter().filter(|i| i.kind.is_error()).count()
    }

    /// Warning-level issues.
    pub fn warnings(&self) -> usize {
        self.issues.len() - self.errors()
    }

    /// Violations whose gap is `<= 0` (copper of two nets overlaps).
    pub fn shorts(&self) -> usize {
        self.violations.iter().filter(|v| v.gap <= 0).count()
    }
}

#[derive(Clone, Copy)]
enum Shape<'a> {
    /// Segment `a`–`b` swept by a disc of radius `r` (`a == b` is a disc).
    Capsule { a: Point, b: Point, r: f64 },
    /// `rect` grown by `r` with round corners (`r == 0`: plain rectangle).
    Rect { rect: Rect, r: f64 },
    /// The polygon `points`, relative to `at`, grown by `r` with round corners.
    Polygon {
        points: &'a [Point],
        at: Point,
        r: f64,
    },
}

struct Item<'a> {
    kind: ItemKind,
    net: Option<NetId>,
    /// Bit `i` = on layer `i`.
    layers: u64,
    shape: Shape<'a>,
    bbox: Rect,
    /// What copper of other nets keeps from it, if it does not ask for more.
    clearance: Nm,
}

impl Item<'_> {
    /// Half-width of a track or via; pads count as infinitely wide (a track joins a pad
    /// when its centre line reaches the pad copper).
    fn radius(&self) -> f64 {
        match (self.kind, self.shape) {
            (ItemKind::Pad, _) => f64::INFINITY,
            (_, Shape::Capsule { r, .. } | Shape::Rect { r, .. } | Shape::Polygon { r, .. }) => r,
        }
    }

    /// For a track: bit 0 if its start, bit 1 if its end lies in `other`'s copper.
    fn ends_covered_by(&self, other: &Item) -> u64 {
        let Shape::Capsule { a, b, .. } = self.shape else {
            return 0;
        };
        let point = |p: Point| Shape::Capsule { a: p, b: p, r: 0.0 };
        let mut bits = 0;
        if distance(point(a), other.shape) <= TOUCH_TOL {
            bits |= 1;
        }
        if distance(point(b), other.shape) <= TOUCH_TOL {
            bits |= 2;
        }
        bits
    }
}

/// Which pads the copper on `board` already joins: one label per pad, equal for pads of a
/// net connected by tracks and vias that really overlap (a graze does not count, see
/// [`IssueKind::WeakConnection`]), then one per track, one per via and one per part of
/// each of `fills`, in this order. Only these fills join copper, not `board.planes`.
pub fn connected_groups(board: &Board, fills: &[Fill]) -> Vec<usize> {
    let items = collect(board);
    let parts: usize = fills.iter().map(Fill::parts).sum();
    let n = items.len() + parts;
    let boxes: Vec<Rect> = items.iter().map(|i| i.bbox.inflate(1)).collect();
    let mut dsu = Dsu::new(n);
    for_each_touch(board, &items, fills, |i, part, _| dsu.union(i, part));
    for_each_candidate_pair(&boxes, |i, j| {
        let (a, b) = (&items[i], &items[j]);
        if a.net.is_some()
            && a.net == b.net
            && a.layers & b.layers != 0
            && distance(a.shape, b.shape) <= TOUCH_TOL - a.radius().min(b.radius())
        {
            dsu.union(i, j);
        }
    });
    (0..n).map(|i| dsu.find(i)).collect()
}

/// How many pads, tracks and vias touch each part of `fills`, over all fills in order.
pub(crate) fn part_users(board: &Board, fills: &[Fill]) -> Vec<usize> {
    let items = collect(board);
    let mut users = vec![(0, 0); fills.iter().map(Fill::parts).sum()];
    for_each_touch(board, &items, fills, |i, part, _| {
        // Two spokes of a pad into one part are one user; they come one after the other.
        let last: &mut (usize, usize) = &mut users[part - items.len()];
        if last.1 != i + 1 {
            *last = (last.0 + 1, i + 1);
        }
    });
    users.into_iter().map(|u| u.0).collect()
}

/// Calls `f(item, part, fill)` for every item that touches a part of a fill of its net;
/// `part` counts on from the last item, over all fills.
fn for_each_touch(
    board: &Board,
    items: &[Item],
    fills: &[Fill],
    mut f: impl FnMut(usize, usize, &Fill),
) {
    let mut first = items.len();
    for fill in fills {
        for (i, item) in items.iter().enumerate() {
            if item.net != Some(fill.net) || item.layers & (1 << fill.layer.0) == 0 {
                continue;
            }
            let point = |p: Point| Shape::Capsule { a: p, b: p, r: 0.0 };
            // Pads are collected first.
            let parts = match item.kind {
                ItemKind::Pad => {
                    let spokes = fill.spokes(&board.pads[i], board.rules.thermal_gap);
                    spokes.into_iter().map(|(part, _)| part).collect()
                }
                _ => {
                    let mut parts = fill.parts_in(item.bbox, |p| distance(point(p), item.shape));
                    // Also by an end on the edge of the copper.
                    if let (ItemKind::Track, Shape::Capsule { a, b, .. }) = (item.kind, item.shape)
                    {
                        parts.extend([a, b].iter().flat_map(|&p| fill.parts_around(p)));
                        parts.sort_unstable();
                        parts.dedup();
                    }
                    parts
                }
            };
            for part in parts {
                f(i, first + part, fill);
            }
        }
        first += fill.parts();
    }
}

/// Run the DRC on everything currently on `board` (pads, tracks, vias).
pub fn check(board: &Board) -> DrcReport {
    let items = collect(board);
    let max_clear = board
        .nets
        .iter()
        .map(|n| board.clearance_of(n.id))
        .chain([board.rules.clearance])
        .max()
        .unwrap_or(0);
    // Two items within `max_clear` of each other have overlapping inflated boxes; the few that ask
    // for more than any net bring all of it themselves.
    let half = max_clear / 2 + 1;
    let room = |c: Nm| if c > max_clear { c + 1 } else { half };
    let boxes: Vec<Rect> = items
        .iter()
        .map(|i| i.bbox.inflate(room(i.clearance)))
        .collect();

    let fills = Fill::all(board);
    let n = items.len() + fills.iter().map(Fill::parts).sum::<usize>();
    let mut dsu = Dsu::new(n);
    // Joined by real overlaps only (see `IssueKind::WeakConnection`).
    let mut strong = Dsu::new(n);
    let mut grazes: Vec<(usize, usize)> = Vec::new();
    // Per item: track ends covered by other copper of the net (bit 0 start, bit 1 end);
    // for vias, the layers on which tracks or pads touch them.
    let mut covered = vec![0u64; items.len()];
    for_each_touch(board, &items, &fills, |i, part, fill| {
        dsu.union(i, part);
        strong.union(i, part);
        match (items[i].kind, items[i].shape) {
            (ItemKind::Via, _) => covered[i] |= 1 << fill.layer.0,
            (ItemKind::Track, Shape::Capsule { a, b, .. }) => {
                for (bit, end) in [(1, a), (2, b)] {
                    if fill.covers(end) {
                        covered[i] |= bit;
                    }
                }
            }
            _ => {}
        }
    });
    let mut violations = Vec::new();
    for_each_candidate_pair(&boxes, |i, j| {
        let (a, b) = (&items[i], &items[j]);
        let shared = a.layers & b.layers;
        if shared == 0 {
            return;
        }
        if a.net.is_some() && a.net == b.net {
            let d = distance(a.shape, b.shape);
            if d <= TOUCH_TOL {
                dsu.union(i, j);
                if d <= TOUCH_TOL - a.radius().min(b.radius()) {
                    strong.union(i, j);
                } else {
                    grazes.push((i, j));
                }
                for (x, y, ix) in [(a, b, i), (b, a, j)] {
                    match x.kind {
                        ItemKind::Track => covered[ix] |= x.ends_covered_by(y),
                        ItemKind::Via if y.kind != ItemKind::Via => covered[ix] |= shared,
                        _ => {}
                    }
                }
            }
            return;
        }
        if a.kind == ItemKind::Pad && b.kind == ItemKind::Pad {
            return;
        }
        let required = a.clearance.max(b.clearance);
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

    let mut issues = Vec::new();
    // Weak connections: grazes between parts that real overlaps do not join.
    let mut bridged = std::collections::HashSet::new();
    for (i, j) in grazes {
        let (ri, rj) = (strong.find(i), strong.find(j));
        if ri != rj && bridged.insert((ri.min(rj), ri.max(rj))) {
            let (a, b) = (&items[i], &items[j]);
            issues.push(Issue {
                kind: IssueKind::WeakConnection,
                layer: Some(LayerId((a.layers & b.layers).trailing_zeros() as u8)),
                net: a.net,
                at: Point::new(
                    (a.bbox.min.x.max(b.bbox.min.x) + a.bbox.max.x.min(b.bbox.max.x)) / 2,
                    (a.bbox.min.y.max(b.bbox.min.y) + a.bbox.max.y.min(b.bbox.max.y)) / 2,
                ),
                measured: 0,
                required: 0,
            });
        }
    }
    for (ix, it) in items.iter().enumerate() {
        match (it.kind, it.shape) {
            (ItemKind::Track, Shape::Capsule { a, b, .. }) => {
                let ends: &[(u64, Point)] = if a == b { &[(3, a)] } else { &[(1, a), (2, b)] };
                for &(bit, p) in ends {
                    if covered[ix] & bit != bit {
                        issues.push(Issue {
                            kind: IssueKind::DanglingTrack,
                            layer: Some(LayerId(it.layers.trailing_zeros() as u8)),
                            net: it.net,
                            at: p,
                            measured: 0,
                            required: 0,
                        });
                    }
                }
            }
            (ItemKind::Via, Shape::Capsule { a, .. }) if covered[ix].count_ones() < 2 => {
                issues.push(Issue {
                    kind: IssueKind::UselessVia,
                    layer: None,
                    net: it.net,
                    at: a,
                    measured: covered[ix].count_ones() as Nm,
                    required: 2,
                });
            }
            _ => {}
        }
    }
    for t in thermals(board, &fills, &Live::new(board, &fills)) {
        if t.is_starved() {
            let pad = &board.pads[t.pad];
            issues.push(Issue {
                kind: IssueKind::StarvedThermal,
                layer: Some(fills[t.fill].layer),
                net: pad.net,
                at: pad.at,
                measured: t.count() as Nm,
                required: MIN_SPOKES as Nm,
            });
        }
    }
    edge_issues(board, &mut issues);
    keepout_issues(board, &mut issues);
    via_issues(board, &mut issues);
    via_in_pad_issues(board, &mut issues);
    pad_entry_issues(board, &mut issues);
    acute_angle_issues(board, &mut issues);
    issues.sort_by_key(|i| (i.kind, i.layer, i.at.x, i.at.y));

    violations.sort_by_key(|v| (v.layer, v.at.x, v.at.y));
    DrcReport {
        violations,
        unconnected,
        incomplete_nets,
        issues,
    }
}

/// Board edge as closed polygon edges (`boundary` + `extra_boundaries`, else the `outline` rectangle).
fn board_edges(board: &Board) -> Vec<(Point, Point)> {
    let mut edges = Vec::new();
    for poly in board.boundaries() {
        for i in 0..poly.len() {
            edges.push((poly[i], poly[(i + 1) % poly.len()]));
        }
    }
    edges
}

fn inside_board(board: &Board, p: Point) -> bool {
    board.contains_point(p)
}

/// Tracks and vias closer than `edge_clearance` to the board edge (or outside it).
fn edge_issues(board: &Board, issues: &mut Vec<Issue>) {
    let edges = board_edges(board);
    let required = board.rules.edge_clearance;
    let mut check = |a: Point, b: Point, r: f64, layer: Option<LayerId>, net: NetId| {
        let (gap, at) = edges
            .iter()
            .map(|&(e0, e1)| {
                let near = if point_seg(a, e0, e1) <= point_seg(b, e0, e1) {
                    a
                } else {
                    b
                };
                (seg_seg(a, b, e0, e1) - r, near)
            })
            .fold((f64::INFINITY, a), |m, x| if x.0 < m.0 { x } else { m });
        let outside = !inside_board(board, a) || !inside_board(board, b);
        if outside || gap < required as f64 - GAP_TOL {
            issues.push(Issue {
                kind: IssueKind::EdgeClearance,
                layer,
                net: Some(net),
                at,
                measured: if outside { 0 } else { gap.floor() as Nm },
                required,
            });
        }
    };
    for t in &board.tracks {
        check(t.start, t.end, t.width as f64 / 2.0, Some(t.layer), t.net);
    }
    for v in &board.vias {
        check(v.at, v.at, v.diameter as f64 / 2.0, None, v.net);
    }
}

/// Tracks and vias in a keep-out area or a cut-out, or too close to it.
fn keepout_issues(board: &Board, issues: &mut Vec<Issue>) {
    for k in &board.keepouts {
        let required = k.clearance(&board.rules);
        let Some(reach) = k.bbox().map(|b| b.inflate(required)) else {
            continue;
        };
        let mut check = |item: Item, a: Point, b: Point, r: f64, layer: Option<LayerId>| {
            if !overlap(reach, item.bbox) {
                return;
            }
            let gap = k.distance(a, b) - r;
            if gap < required as f64 - GAP_TOL {
                issues.push(Issue {
                    kind: if k.cutout {
                        IssueKind::EdgeClearance
                    } else {
                        IssueKind::Keepout
                    },
                    layer,
                    net: item.net,
                    at: Point::new(
                        (reach.min.x.max(item.bbox.min.x) + reach.max.x.min(item.bbox.max.x)) / 2,
                        (reach.min.y.max(item.bbox.min.y) + reach.max.y.min(item.bbox.max.y)) / 2,
                    ),
                    measured: gap.floor() as Nm,
                    required,
                });
            }
        };
        for t in board
            .tracks
            .iter()
            .filter(|t| k.tracks && k.on_layer(t.layer))
        {
            let r = t.width as f64 / 2.0;
            check(track_item(board, t), t.start, t.end, r, Some(t.layer));
        }
        for v in board.vias.iter().filter(|_| k.vias) {
            let (lo, hi) = (v.from.0.min(v.to.0), v.from.0.max(v.to.0));
            if (lo..=hi).any(|l| k.on_layer(LayerId(l))) {
                check(
                    via_item(board, v),
                    v.at,
                    v.at,
                    v.diameter as f64 / 2.0,
                    None,
                );
            }
        }
    }
}

fn overlap(a: Rect, b: Rect) -> bool {
    a.min.x <= b.max.x && b.min.x <= a.max.x && a.min.y <= b.max.y && b.min.y <= a.max.y
}

/// Via rings and drill-to-drill spacing.
fn via_issues(board: &Board, issues: &mut Vec<Issue>) {
    let rules = &board.rules;
    for v in &board.vias {
        let ring = (v.diameter - v.drill) / 2;
        if ring < rules.min_annular_ring {
            issues.push(Issue {
                kind: IssueKind::AnnularRing,
                layer: None,
                net: Some(v.net),
                at: v.at,
                measured: ring,
                required: rules.min_annular_ring,
            });
        }
    }
    let mut order: Vec<&Via> = board.vias.iter().collect();
    order.sort_by_key(|v| v.at.x);
    let max_drill = order.iter().map(|v| v.drill).max().unwrap_or(0);
    for (k, a) in order.iter().enumerate() {
        for b in &order[k + 1..] {
            if b.at.x - a.at.x > max_drill + rules.hole_to_hole {
                break;
            }
            let d = ((b.at.x - a.at.x) as f64).hypot((b.at.y - a.at.y) as f64);
            let gap = d - (a.drill + b.drill) as f64 / 2.0;
            if gap < rules.hole_to_hole as f64 - GAP_TOL {
                issues.push(Issue {
                    kind: IssueKind::HoleSpacing,
                    layer: None,
                    net: Some(a.net),
                    at: Point::new((a.at.x + b.at.x) / 2, (a.at.y + b.at.y) / 2),
                    measured: gap.floor() as Nm,
                    required: rules.hole_to_hole,
                });
            }
        }
    }
    // Via drills against the plated holes of through-hole pads, where the input has them.
    let mut holes: Vec<(&Pad, Nm)> = board
        .pads
        .iter()
        .filter_map(|p| p.drill.map(|d| (p, d)))
        .collect();
    holes.sort_by_key(|(p, _)| p.at.x);
    let max_hole = holes.iter().map(|h| h.1).max().unwrap_or(0);
    for v in &board.vias {
        let reach = (max_hole + v.drill) / 2 + rules.hole_to_hole;
        let first = holes.partition_point(|(p, _)| p.at.x < v.at.x - reach);
        for &(p, d) in holes[first..]
            .iter()
            .take_while(|(p, _)| p.at.x <= v.at.x + reach)
        {
            let dist = ((p.at.x - v.at.x) as f64).hypot((p.at.y - v.at.y) as f64);
            let gap = dist - (d + v.drill) as f64 / 2.0;
            if gap < rules.hole_to_hole as f64 - GAP_TOL {
                issues.push(Issue {
                    kind: IssueKind::HoleSpacing,
                    layer: None,
                    net: Some(v.net),
                    at: Point::new((p.at.x + v.at.x) / 2, (p.at.y + v.at.y) / 2),
                    measured: gap.floor() as Nm,
                    required: rules.hole_to_hole,
                });
            }
        }
    }
}

/// Vias whose drill overlaps a small SMD pad of the same net (wicks solder during reflow).
/// Large SMD pads (thermal pads, tabs: narrow side >= 2.5 * via diameter) are allowed.
fn via_in_pad_issues(board: &Board, issues: &mut Vec<Issue>) {
    for v in &board.vias {
        let (lo, hi) = (v.from.0.min(v.to.0), v.from.0.max(v.to.0));
        let drill_r = v.drill as f64 / 2.0;
        for pad in &board.pads {
            if pad.net != Some(v.net) || pad.layers.len() != 1 {
                continue;
            }
            let layer = pad.layers[0];
            if layer.0 < lo || layer.0 > hi {
                continue;
            }
            let bb = pad.shape.bbox(pad.at);
            if 2 * bb.width().min(bb.height()) >= 5 * v.diameter {
                continue;
            }
            let d = pad.shape.distance(pad.at, v.at);
            if d < drill_r - GAP_TOL {
                issues.push(Issue {
                    kind: IssueKind::ViaInPad,
                    layer: Some(layer),
                    net: Some(v.net),
                    at: v.at,
                    measured: d.floor().max(0.0) as Nm,
                    required: v.drill / 2,
                });
            }
        }
    }
}

/// If `t` enters `pad` (same net and layer, one end inside the pad and the other outside)
/// so far off-centre that its cross-section overhangs the pad more than it would from the
/// pad's centre, returns `(end_in_pad, overhang_nm)`.
fn pad_entry_overhang(pad: &Pad, t: &Track) -> Option<(Point, Nm)> {
    if t.start == t.end || pad.net != Some(t.net) || !pad.layers.contains(&t.layer) {
        return None;
    }
    let ds = pad.shape.distance(pad.at, t.start);
    let de = pad.shape.distance(pad.at, t.end);
    let p_in = match (ds <= TOUCH_TOL, de <= TOUCH_TOL) {
        (true, false) => t.start,
        (false, true) => t.end,
        _ => return None,
    };
    let dx = (t.end.x - t.start.x) as f64;
    let dy = (t.end.y - t.start.y) as f64;
    let len = dx.hypot(dy);
    // Half the track width, perpendicular to it.
    let half = t.width as f64 / 2.0;
    let (nx, ny) = (-dy / len * half, dx / len * half);
    let overhang_at = |p: Point| {
        let side = |s: f64| {
            let (x, y) = (p.x as f64 + s * nx, p.y as f64 + s * ny);
            pad.shape
                .distance(pad.at, Point::new(x.round() as Nm, y.round() as Nm))
        };
        side(1.0).max(side(-1.0))
    };
    let overhang = overhang_at(p_in);
    // A track wider than the pad overhangs it even when centred: that much is fine.
    (overhang > overhang_at(pad.at) + TOUCH_TOL).then(|| (p_in, overhang.round() as Nm))
}

/// Tracks that end in a pad of their net so far off-centre that their copper overhangs the
/// pad there: the cross-section of the track at that end (perpendicular to it, as wide as
/// the track) is not all on the pad's copper. Exact for every pad shape and direction, so an
/// oblique entry whose end is well inside the pad is fine, and one near a corner is not.
/// A track wider than the pad may overhang it as much as it would from the pad's centre.
fn pad_entry_issues(board: &Board, issues: &mut Vec<Issue>) {
    for t in board.tracks.iter().filter(|t| t.start != t.end) {
        for pad in &board.pads {
            if let Some((p_in, overhang)) = pad_entry_overhang(pad, t) {
                issues.push(Issue {
                    kind: IssueKind::PadEntry,
                    layer: Some(t.layer),
                    net: Some(t.net),
                    at: p_in,
                    measured: overhang,
                    required: 0,
                });
            }
        }
    }
}

/// Tracks of one net that end at the same point and leave it less than 90° apart,
/// where the point is not inside a pad of the net (pad copper fills the wedge).
fn acute_angle_issues(board: &Board, issues: &mut Vec<Issue>) {
    use std::collections::HashMap;
    let mut ends: HashMap<(LayerId, NetId, Point), Vec<Point>> = HashMap::new();
    for t in board.tracks.iter().filter(|t| t.start != t.end) {
        ends.entry((t.layer, t.net, t.start))
            .or_default()
            .push(t.end);
        ends.entry((t.layer, t.net, t.end))
            .or_default()
            .push(t.start);
    }
    for ((layer, net, p), others) in ends {
        let mut worst: Option<f64> = None;
        for (k, &a) in others.iter().enumerate() {
            for &b in &others[k + 1..] {
                let u = ((a.x - p.x) as f64, (a.y - p.y) as f64);
                let v = ((b.x - p.x) as f64, (b.y - p.y) as f64);
                let angle = (u.0 * v.1 - u.1 * v.0).atan2(u.0 * v.0 + u.1 * v.1).abs();
                // 89.9° and below: a hair of tolerance for rounded coordinates.
                if angle < 89.9f64.to_radians() && worst.is_none_or(|w| angle < w) {
                    worst = Some(angle);
                }
            }
        }
        let Some(angle) = worst else { continue };
        let in_pad = board.pads.iter().any(|pad| {
            pad.net == Some(net)
                && pad.layers.contains(&layer)
                && pad.shape.distance(pad.at, p) <= TOUCH_TOL
        });
        if !in_pad {
            issues.push(Issue {
                kind: IssueKind::AcuteAngle,
                layer: Some(layer),
                net: Some(net),
                at: p,
                measured: (angle.to_degrees() * 1000.0).round() as Nm,
                required: 90_000,
            });
        }
    }
    t_junction_angles(board, issues);
}

/// A track that ends in the middle of another track of its net (not at one of its ends,
/// which [`acute_angle_issues`] handles) leaves a wedge on each side of the branch; the
/// narrower one is the angle. A branch at right angles is the only one without a trap.
fn t_junction_angles(board: &Board, issues: &mut Vec<Issue>) {
    use std::collections::HashMap;
    let mut groups: HashMap<(LayerId, NetId), Vec<&Track>> = HashMap::new();
    for t in board.tracks.iter().filter(|t| t.start != t.end) {
        groups.entry((t.layer, t.net)).or_default().push(t);
    }
    let near = |a: Point, b: Point| ((a.x - b.x) as f64).hypot((a.y - b.y) as f64) <= TOUCH_TOL;
    for ((layer, net), tracks) in groups {
        for branch in &tracks {
            for (p, far) in [(branch.start, branch.end), (branch.end, branch.start)] {
                let mut worst: Option<f64> = None;
                for main in &tracks {
                    if std::ptr::eq(*branch, *main)
                        || near(p, main.start)
                        || near(p, main.end)
                        || point_seg(p, main.start, main.end) > TOUCH_TOL
                    {
                        continue;
                    }
                    let u = ((far.x - p.x) as f64, (far.y - p.y) as f64);
                    let v = (
                        (main.end.x - main.start.x) as f64,
                        (main.end.y - main.start.y) as f64,
                    );
                    let angle = (u.0 * v.1 - u.1 * v.0)
                        .abs()
                        .atan2((u.0 * v.0 + u.1 * v.1).abs());
                    // `atan2` of |cross| and |dot| is the narrower of the two wedges.
                    if angle < 89.9f64.to_radians() && worst.is_none_or(|w| angle < w) {
                        worst = Some(angle);
                    }
                }
                let Some(angle) = worst else { continue };
                let in_pad = board.pads.iter().any(|pad| {
                    pad.net == Some(net)
                        && pad.layers.contains(&layer)
                        && pad.shape.distance(pad.at, p) <= TOUCH_TOL
                });
                if !in_pad {
                    issues.push(Issue {
                        kind: IssueKind::AcuteAngle,
                        layer: Some(layer),
                        net: Some(net),
                        at: p,
                        measured: (angle.to_degrees() * 1000.0).round() as Nm,
                        required: 90_000,
                    });
                }
            }
        }
    }
}

fn layer_bits(from: LayerId, to: LayerId) -> u64 {
    let (lo, hi) = (from.0.min(to.0), from.0.max(to.0));
    (lo..=hi).fold(0, |m, l| m | 1u64 << l)
}

fn pad_copper(p: &Pad) -> Shape<'_> {
    match &p.shape {
        PadShape::Rect { .. } => Shape::Rect {
            rect: p.shape.bbox(p.at),
            r: 0.0,
        },
        &PadShape::RoundRect { r, .. } => Shape::Rect {
            rect: p.shape.bbox(p.at).inflate(-r),
            r: r as f64,
        },
        &PadShape::Circle { d } => Shape::Capsule {
            a: p.at,
            b: p.at,
            r: d as f64 / 2.0,
        },
        PadShape::Polygon { points, grow } => Shape::Polygon {
            points,
            at: p.at,
            r: *grow as f64,
        },
    }
}

fn collect(board: &Board) -> Vec<Item<'_>> {
    let mut items: Vec<Item> =
        Vec::with_capacity(board.pads.len() + board.tracks.len() + board.vias.len());
    for p in &board.pads {
        let shape = pad_copper(p);
        items.push(Item {
            kind: ItemKind::Pad,
            net: p.net,
            layers: p.layers.iter().fold(0, |m, l| m | 1u64 << l.0),
            shape,
            bbox: p.shape.bbox(p.at),
            clearance: board.pad_clearance(p),
        });
    }
    for t in &board.tracks {
        items.push(track_item(board, t));
    }
    for v in &board.vias {
        items.push(via_item(board, v));
    }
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
        (Shape::Polygon { points, at, r }, o) | (o, Shape::Polygon { points, at, r }) => {
            let p: Vec<Point> = points
                .iter()
                .map(|p| Point::new(p.x + at.x, p.y + at.y))
                .collect();
            let (q, ro) = match o {
                Shape::Capsule { a, b, r } => (vec![a, b], r),
                Shape::Rect { rect, r } => (corners(rect).to_vec(), r),
                Shape::Polygon { points, at, r } => (
                    points
                        .iter()
                        .map(|p| Point::new(p.x + at.x, p.y + at.y))
                        .collect(),
                    r,
                ),
            };
            ring_ring(&p, &q) - r - ro
        }
    }
}

fn corners(r: Rect) -> [Point; 4] {
    [
        r.min,
        Point::new(r.max.x, r.min.y),
        r.max,
        Point::new(r.min.x, r.max.y),
    ]
}

/// Distance between two polygons (two points: a segment, one: a point), `0` if they overlap.
fn ring_ring(p: &[Point], q: &[Point]) -> f64 {
    let (Some(&p0), Some(&q0)) = (p.first(), q.first()) else {
        return f64::INFINITY;
    };
    // One inside the other, or an edge of one reaches an edge of the other.
    if point_in_polygon(p0, q) || point_in_polygon(q0, p) {
        return 0.0;
    }
    let edges = |r: &'_ [Point], i: usize| (r[i], r[(i + 1) % r.len()]);
    let mut d = f64::INFINITY;
    for i in 0..p.len() {
        for j in 0..q.len() {
            let ((a, b), (c, e)) = (edges(p, i), edges(q, j));
            d = d.min(seg_seg(a, b, c, e));
        }
    }
    d
}

fn seg_rect(a: Point, b: Point, r: Rect) -> f64 {
    let inside = |p: Point| p.x >= r.min.x && p.x <= r.max.x && p.y >= r.min.y && p.y <= r.max.y;
    if inside(a) || inside(b) {
        return 0.0;
    }
    let c = corners(r);
    (0..4)
        .map(|i| seg_seg(a, b, c[i], c[(i + 1) % 4]))
        .fold(f64::INFINITY, f64::min)
}

/// Distance between the copper of two pads (`<= 0` if they touch), whatever their layers.
pub fn pad_gap(a: &Pad, b: &Pad) -> f64 {
    distance(pad_copper(a), pad_copper(b))
}

/// Clearance queries for copper that is being edited (e.g. a router's post-pass): an
/// index of the pads, tracks and vias of a board, to which tracks can be added and from
/// which they can be removed, and that answers "may this track go here?" with exactly the
/// distances and tolerances of [`check`]. Only items of *other* nets are obstacles.
pub struct ClearanceIndex<'a> {
    board: &'a Board,
    items: Vec<Option<Item<'a>>>,
    buckets: std::collections::HashMap<(Nm, Nm), Vec<u32>>,
    max_clear: Nm,
    /// Board edge as closed polygon edges.
    edges: Vec<(Point, Point)>,
    /// Keep-out areas for tracks with the box that is too close to them, and that distance.
    keepouts: Vec<(&'a crate::Keepout, Rect, Nm)>,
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
        let edges = board_edges(board);
        let areas = board.keepouts.iter().filter(|k| k.tracks);
        let keepouts = areas.filter_map(|k| {
            let clearance = k.clearance(&board.rules);
            Some((k, k.bbox()?.inflate(clearance), clearance))
        });
        let mut index = Self {
            board,
            items: Vec::new(),
            buckets: Default::default(),
            max_clear,
            edges,
            keepouts: keepouts.collect(),
        };
        for item in collect(board) {
            index.push(item);
        }
        index
    }

    fn push(&mut self, item: Item<'a>) -> usize {
        let id = self.items.len();
        for key in Self::keys(self.reach(&item)) {
            self.buckets.entry(key).or_default().push(id as u32);
        }
        self.items.push(Some(item));
        id
    }

    /// Where an item is looked for: farther out than its copper if it asks for more room than any
    /// net does.
    fn reach(&self, item: &Item) -> Rect {
        item.bbox.inflate((item.clearance - self.max_clear).max(0))
    }

    fn keys(b: Rect) -> impl Iterator<Item = (Nm, Nm)> {
        let (x0, y0) = (b.min.x.div_euclid(BUCKET), b.min.y.div_euclid(BUCKET));
        let (x1, y1) = (b.max.x.div_euclid(BUCKET), b.max.y.div_euclid(BUCKET));
        (y0..=y1).flat_map(move |y| (x0..=x1).map(move |x| (x, y)))
    }

    /// Add a track; returns its id for [`Self::remove`].
    pub fn insert_track(&mut self, t: &Track) -> usize {
        self.push(track_item(self.board, t))
    }

    /// Add a via (on every layer it spans).
    pub fn insert_via(&mut self, v: &Via) -> usize {
        self.push(via_item(self.board, v))
    }

    /// Remove an item added by [`Self::insert_track`] or [`Self::insert_via`].
    pub fn remove(&mut self, id: usize) {
        if let Some(item) = self.items[id].take() {
            for key in Self::keys(self.reach(&item)) {
                if let Some(v) = self.buckets.get_mut(&key) {
                    v.retain(|&i| i as usize != id);
                }
            }
        }
    }

    /// Indices (into `board.pads`) of the pads of `t`'s net on its layer that `t` strongly
    /// touches (centreline reaches copper, matching [`connected_groups`] / [`IssueKind::WeakConnection`]).
    pub fn own_pads_touched(&self, t: &Track) -> Vec<usize> {
        let item = track_item(self.board, t);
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
                    && distance(item.shape, o.shape) <= TOUCH_TOL - item.radius().min(o.radius())
                {
                    out.push(id);
                }
            }
        }
        out
    }

    /// Does `t` avoid overhanging any pad of its net that it enters (see [`IssueKind::PadEntry`])?
    pub fn pad_entry_ok(&self, t: &Track) -> bool {
        self.own_pads_touched(t)
            .into_iter()
            .all(|id| pad_entry_overhang(&self.board.pads[id], t).is_none())
    }

    /// How many pads of its net `t` enters so that it overhangs them. Unlike [`Self::pad_entry_ok`]
    /// it finds the same pads for every width, so tracks of different widths can be compared.
    pub fn overhung_pads(&self, t: &Track) -> usize {
        let line = Track {
            width: 0,
            ..t.clone()
        };
        let pads = self.own_pads_touched(&line).into_iter();
        pads.filter(|&id| pad_entry_overhang(&self.board.pads[id], t).is_some())
            .count()
    }

    /// Would `t` keep its clearance from every item of another net on its layer and from
    /// keep-out areas, and `edge_clearance` from the board edge (inside it)?
    pub fn track_fits(&self, t: &Track) -> bool {
        self.track_fits_with(t, self.board.clearance_of(t.net))
    }

    /// The same if other nets have to keep `own` from it.
    fn track_fits_with(&self, t: &Track, own: Nm) -> bool {
        let item = track_item(self.board, t);
        let r = t.width as f64 / 2.0;
        if !self.board.contains_point(t.start) || !self.board.contains_point(t.end) {
            return false;
        }
        let edge_clearance = self.board.rules.edge_clearance;
        let near_edge = item.bbox.inflate(edge_clearance.max(0) + 1);
        if self.edges.iter().any(|&(a, b)| {
            let edge = Rect::new(
                Point::new(a.x.min(b.x), a.y.min(b.y)),
                Point::new(a.x.max(b.x), a.y.max(b.y)),
            );
            overlap(edge, near_edge)
                && seg_seg(t.start, t.end, a, b) - r < edge_clearance as f64 - GAP_TOL
        }) {
            return false;
        }
        if self.keepouts.iter().any(|&(k, near, clearance)| {
            overlap(near, item.bbox)
                && k.on_layer(t.layer)
                && k.distance(t.start, t.end) - r < clearance as f64 - GAP_TOL
        }) {
            return false;
        }
        let reach = item.bbox.inflate(own.max(self.max_clear) + 1);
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
                if distance(item.shape, o.shape) < o.clearance.max(own) as f64 - GAP_TOL {
                    return false;
                }
            }
        }
        true
    }

    /// Does the through via `v` keep its distance from everything: as [`Self::track_fits`] on
    /// every layer, its drill from those of `vias` (the others, of any net) and of pads, and the
    /// whole of it from the pads of its own net?
    pub fn via_fits<'v>(&self, v: &Via, mut vias: impl Iterator<Item = &'v Via>) -> bool {
        let board = self.board;
        let r = &board.rules;
        let layers = || (0..board.copper_layer_count()).map(|l| LayerId(l as u8));
        // As wide as a track on every layer.
        let clear = |l| {
            let ring = Track {
                start: v.at,
                end: v.at,
                width: v.diameter,
                layer: l,
                net: v.net,
            };
            self.track_fits_with(&ring, board.via_clearance(v))
        };
        // The hole in a pad: exact where the input gives the drill, any net; else at most as
        // big as its ring allows (a DSN does not say), for pads of the via's own net.
        let hole = r.hole_to_hole + v.drill / 2 - r.min_annular_ring;
        let from_pad = hole.max(v.diameter / 2) as f64;
        let on_pad = |p: &Pad| match p.hole_reach(v.drill, r.hole_to_hole) {
            Some(reach) => {
                let d = ((p.at.x - v.at.x) as f64).hypot((p.at.y - v.at.y) as f64);
                d < reach as f64
                    || (p.net == Some(v.net)
                        && p.shape.distance(p.at, v.at) < (v.diameter / 2) as f64)
            }
            None => p.net == Some(v.net) && p.shape.distance(p.at, v.at) < from_pad,
        };
        let too_close = |o: &Via| {
            let d = ((o.at.x - v.at.x) as f64).hypot((o.at.y - v.at.y) as f64);
            d < ((o.drill + v.drill) / 2 + r.hole_to_hole) as f64
        };
        let kept_out = board.keepouts.iter().any(|k| {
            let room = (k.clearance(r) + v.diameter / 2) as f64;
            k.vias && layers().any(|l| k.on_layer(l)) && k.distance(v.at, v.at) < room
        });
        !kept_out && !vias.any(too_close) && layers().all(clear) && !board.pads.iter().any(on_pad)
    }
}

fn via_item(board: &Board, v: &Via) -> Item<'static> {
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
        clearance: board.via_clearance(v),
    }
}

fn track_item(board: &Board, t: &Track) -> Item<'static> {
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
        clearance: board.clearance_of(t.net),
    }
}

pub struct Dsu(Vec<usize>);

impl Dsu {
    pub fn new(n: usize) -> Self {
        Self((0..n).collect())
    }

    pub fn find(&mut self, mut x: usize) -> usize {
        while self.0[x] != x {
            self.0[x] = self.0[self.0[x]];
            x = self.0[x];
        }
        x
    }

    pub fn union(&mut self, a: usize, b: usize) {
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
                drill: None,
                clearance: None,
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

    /// A pad turned by 45° is not the box around it, and one off its position is on one side.
    #[test]
    fn polygon_pads_are_measured_at_their_copper() {
        let p = Point::new;
        let diamond = PadShape::Polygon {
            points: vec![p(mm(1.0), 0), p(0, mm(1.0)), p(-mm(1.0), 0), p(0, -mm(1.0))],
            grow: 0,
        };
        let o = p(0, 0);
        assert_eq!(diamond.distance(o, p(mm(0.4), mm(0.4))), 0.0);
        let corner = diamond.distance(o, p(mm(1.0), mm(1.0)));
        assert!((corner - mm(1.0) as f64 / 2f64.sqrt()).abs() < 1.0);
        // The same through the DRC: a track past the corner of the box, on both sides of it.
        let mut b = board();
        b.tracks = vec![track(1, 2.0, 2.0, 0)];
        let y = b.tracks[0].start.y;
        for (off, faults) in [(1.25, 0), (0.95, 1)] {
            b.pads.push(Pad {
                name: None,
                at: p(mm(5.0), y + mm(off + 0.1)),
                shape: PadShape::Polygon {
                    // Off-centre: copper only on the side away from the track.
                    points: vec![p(-mm(1.0), 0), p(mm(1.0), 0)],
                    grow: mm(1.0),
                },
                layers: vec![LayerId(0)],
                net: Some(NetId(2)),
                drill: None,
                clearance: None,
            });
            let v = check(&b).violations;
            assert_eq!(v.len(), faults, "{off}: {v:?}");
            b.pads.pop();
        }
        // A disc is a disc, and the box follows the copper.
        let disc = PadShape::Polygon {
            points: vec![p(mm(2.0), 0)],
            grow: mm(0.5),
        };
        assert_eq!(disc.distance(o, p(mm(3.0), 0)), mm(0.5) as f64);
        assert_eq!(disc.bbox(o).min, p(mm(1.5), -mm(0.5)));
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
            drill: None,
            clearance: None,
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

    fn kinds(r: &DrcReport) -> Vec<IssueKind> {
        r.issues.iter().map(|i| i.kind).collect()
    }

    fn via(x: f64, y: f64, net: u32) -> Via {
        Via {
            at: Point::new(mm(x), mm(y)),
            diameter: mm(0.6),
            drill: mm(0.3),
            from: LayerId(0),
            to: LayerId(1),
            net: NetId(net),
        }
    }

    #[test]
    fn copper_near_the_board_edge() {
        let mut b = board();
        b.tracks = vec![track(1, 2.0, 2.0, 0), track(2, 6.0, 6.0, 0)];
        // A net-B track 0.2 mm (copper) from the bottom edge y = 0: 0.1 + 0.2 = 0.3.
        b.tracks.push(Track {
            start: Point::new(mm(12.0), mm(0.3)),
            end: Point::new(mm(15.0), mm(0.3)),
            ..track(2, 0.0, 0.0, 0)
        });
        b.tracks.push(Track {
            start: Point::new(mm(10.0), mm(6.0)),
            end: Point::new(mm(12.0), mm(0.3)),
            ..track(2, 0.0, 0.0, 0)
        });
        let r = check(&b);
        let edge: Vec<_> = r
            .issues
            .iter()
            .filter(|i| i.kind == IssueKind::EdgeClearance)
            .collect();
        assert_eq!(edge.len(), 2, "{r:#?}");
        assert!((edge[0].measured - mm(0.2)).abs() <= 1);
        assert!(!r.is_clean());
        b.rules.edge_clearance = mm(0.2);
        assert!(!kinds(&check(&b)).contains(&IssueKind::EdgeClearance));
    }

    #[test]
    fn copper_near_a_cutout() {
        let mut b = board();
        // Copper 0.25 mm below the hole: enough for a keep-out, not for an edge.
        b.tracks = vec![track(1, 2.0, 2.0, 0)];
        let (x0, x1, y0, y1) = (mm(5.0), mm(6.0), mm(2.35), mm(3.0));
        b.keepouts = vec![crate::Keepout {
            outline: vec![
                Point::new(x0, y0),
                Point::new(x1, y0),
                Point::new(x1, y1),
                Point::new(x0, y1),
            ],
            holes: vec![],
            grow: 0,
            layers: vec![],
            tracks: true,
            vias: true,
            cutout: false,
            hole: None,
        }];
        let found = |b: &Board| {
            let k = kinds(&check(b));
            let has = |x| k.contains(&x);
            (has(IssueKind::Keepout), has(IssueKind::EdgeClearance))
        };
        assert_eq!(found(&b), (false, false));
        b.keepouts[0].cutout = true;
        assert_eq!(found(&b), (false, true));
    }

    #[test]
    fn vias_drills_and_rings() {
        let mut b = board();
        b.tracks = vec![track(1, 2.0, 2.0, 0), track(2, 6.0, 6.0, 0)];
        // Same net, 0.4 mm apart: copper overlaps (fine), drill walls 0.1 mm (< 0.25).
        b.vias = vec![via(5.0, 2.0, 1), via(5.4, 2.0, 1)];
        b.vias[1].diameter = mm(0.45); // ring 0.075 mm
        let k = kinds(&check(&b));
        assert!(k.contains(&IssueKind::HoleSpacing), "{k:?}");
        assert!(k.contains(&IssueKind::AnnularRing), "{k:?}");
    }

    #[test]
    fn dangling_stub_and_useless_via() {
        let mut b = board();
        b.tracks = vec![track(1, 2.0, 2.0, 0), track(2, 6.0, 6.0, 0)];
        // Net A: a branch from the middle of its track up to a via that goes nowhere.
        b.tracks.push(Track {
            start: Point::new(mm(6.0), mm(2.0)),
            end: Point::new(mm(6.0), mm(3.5)),
            ..track(1, 0.0, 0.0, 0)
        });
        b.vias.push(via(6.0, 3.5, 1));
        let r = check(&b);
        assert_eq!(kinds(&r), vec![IssueKind::UselessVia], "{r:#?}");
        assert!(r.is_clean(), "warnings do not make a board unclean");
        // Without the via the branch is an antenna.
        b.vias.clear();
        let r = check(&b);
        assert_eq!(kinds(&r), vec![IssueKind::DanglingTrack], "{r:#?}");
        assert!(!r.is_clean());
    }

    #[test]
    fn grazing_join_is_weak() {
        let mut b = board();
        b.tracks = vec![track(2, 6.0, 6.0, 0)];
        // Net A in two parts that only touch side by side (copper edges meet at y = 2.1).
        b.tracks.push(Track {
            end: Point::new(mm(6.0), mm(2.0)),
            ..track(1, 2.0, 2.0, 0)
        });
        b.tracks.push(Track {
            start: Point::new(mm(5.0), mm(2.2)),
            end: Point::new(mm(10.0), mm(2.2)),
            ..track(1, 0.0, 0.0, 0)
        });
        let r = check(&b);
        assert_eq!(r.unconnected, 0, "the DRC's connectivity counts touching");
        assert!(kinds(&r).contains(&IssueKind::WeakConnection), "{r:#?}");
        assert!(!r.is_clean());
    }

    #[test]
    fn acute_angle_outside_pads() {
        let mut b = board();
        b.tracks = vec![track(2, 6.0, 6.0, 0)];
        // Net A: to (6, 2), on to (10, 2), and a spur from (6, 2) back to (3, 3.5).
        b.tracks.push(Track {
            end: Point::new(mm(6.0), mm(2.0)),
            ..track(1, 2.0, 2.0, 0)
        });
        b.tracks.push(Track {
            start: Point::new(mm(6.0), mm(2.0)),
            ..track(1, 2.0, 2.0, 0)
        });
        b.tracks.push(Track {
            start: Point::new(mm(6.0), mm(2.0)),
            end: Point::new(mm(4.0), mm(4.0)),
            ..track(1, 0.0, 0.0, 0)
        });
        b.pads.push(Pad {
            name: None,
            at: Point::new(mm(4.0), mm(4.0)),
            shape: PadShape::Circle { d: mm(1.0) },
            layers: vec![LayerId(0)],
            net: Some(NetId(1)),
            drill: None,
            clearance: None,
        });
        let r = check(&b);
        assert_eq!(kinds(&r), vec![IssueKind::AcuteAngle], "{r:#?}");
        assert_eq!(r.issues[0].measured, 45_000);
        assert!(r.is_clean());
    }

    #[test]
    fn acute_angle_where_a_track_ends_in_the_middle_of_another() {
        let mut b = board();
        b.tracks = vec![track(2, 6.0, 6.0, 0)];
        // Net A runs along y = 2 from x = 2 to 10 ...
        b.tracks.push(Track {
            end: Point::new(mm(10.0), mm(2.0)),
            ..track(1, 2.0, 2.0, 0)
        });
        // ... and a branch ends on it at x = 6, at 45°, and another at 90°.
        b.tracks.push(Track {
            start: Point::new(mm(6.0), mm(2.0)),
            end: Point::new(mm(4.0), mm(4.0)),
            ..track(1, 0.0, 0.0, 0)
        });
        b.tracks.push(Track {
            start: Point::new(mm(8.0), mm(2.0)),
            end: Point::new(mm(8.0), mm(4.0)),
            ..track(1, 0.0, 0.0, 0)
        });
        // Pads at the far ends, so that nothing dangles.
        for (x, y) in [(4.0, 4.0), (8.0, 4.0), (2.0, 2.0), (10.0, 2.0)] {
            b.pads.push(Pad {
                name: None,
                at: Point::new(mm(x), mm(y)),
                shape: PadShape::Circle { d: mm(1.0) },
                layers: vec![LayerId(0)],
                net: Some(NetId(1)),
                drill: None,
                clearance: None,
            });
        }
        let r = check(&b);
        assert_eq!(kinds(&r), vec![IssueKind::AcuteAngle], "{r:#?}");
        assert_eq!(r.issues[0].measured, 45_000);
        assert_eq!(r.issues[0].at, Point::new(mm(6.0), mm(2.0)));
        assert!(r.is_clean());
    }

    #[test]
    fn via_in_small_smd_pad_is_a_warning() {
        let mut b = board();
        // Net 1: small SMD pad (1.0 x 1.0 mm < 2.5 * 0.6 mm) joined via B.Cu to a THT pad.
        b.pads[0].layers = vec![LayerId(0)];
        b.pads[0].shape = PadShape::Rect {
            w: mm(1.0),
            h: mm(1.0),
        };
        b.pads[1].layers = vec![LayerId(0), LayerId(1)];
        b.tracks = vec![
            Track {
                start: Point::new(mm(2.0), mm(2.0)),
                end: Point::new(mm(10.0), mm(2.0)),
                width: mm(0.2),
                layer: LayerId(1),
                net: NetId(1),
            },
            track(2, 6.0, 6.0, 0),
        ];
        // Via right in the small SMD pad's centre → ViaInPad warning (still clean).
        b.vias = vec![via(2.0, 2.0, 1)];
        let r = check(&b);
        assert_eq!(kinds(&r), vec![IssueKind::ViaInPad], "{r:#?}");
        assert!(r.is_clean());

        // Move via outside the pad so its drill clears the pad copper → no ViaInPad.
        b.vias[0].at = Point::new(mm(3.0), mm(2.0));
        b.tracks.push(Track {
            start: Point::new(mm(2.0), mm(2.0)),
            end: Point::new(mm(3.0), mm(2.0)),
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(1),
        });
        b.tracks[0].start = Point::new(mm(3.0), mm(2.0));
        let r = check(&b);
        assert!(!kinds(&r).contains(&IssueKind::ViaInPad), "{r:#?}");

        // Large SMD thermal pad (2.0 x 2.0 mm >= 2.5 * 0.6 mm) allows a via inside.
        b.pads[0].shape = PadShape::Rect {
            w: mm(2.0),
            h: mm(2.0),
        };
        b.vias[0].at = Point::new(mm(2.0), mm(2.0));
        b.tracks[0].start = Point::new(mm(2.0), mm(2.0));
        b.tracks.pop();
        let r = check(&b);
        assert!(!kinds(&r).contains(&IssueKind::ViaInPad), "{r:#?}");
    }

    #[test]
    fn off_centre_pad_entry_is_a_warning() {
        let mut b = board();
        b.pads[0].shape = PadShape::Rect {
            w: mm(1.6),
            h: mm(0.8),
        };
        b.tracks = vec![track(2, 6.0, 6.0, 0)];
        // Track enters pad 0 (centre 2.0, 2.0; height 0.8 -> half 0.4; width 0.2 -> limit 0.3)
        // horizontally at y = 2.35: overhangs the top edge (0.35 + 0.10 > 0.40).
        b.tracks.push(Track {
            start: Point::new(mm(2.0), mm(2.35)),
            end: Point::new(mm(10.0), mm(2.35)),
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(1),
        });
        let r = check(&b);
        assert!(kinds(&r).contains(&IssueKind::PadEntry), "{r:#?}");
        assert!(r.is_clean());

        // Centred entry (y = 2.0) is clean.
        b.tracks[1].start.y = mm(2.0);
        b.tracks[1].end.y = mm(2.0);
        let r = check(&b);
        assert!(!kinds(&r).contains(&IssueKind::PadEntry), "{r:#?}");

        // Perpendicular entry into the long side (x = 2.5, half-width 0.8 -> limit 0.7) is clean.
        b.tracks[1] = Track {
            start: Point::new(mm(2.5), mm(2.0)),
            end: Point::new(mm(2.5), mm(4.0)),
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(1),
        };
        b.tracks.push(Track {
            start: Point::new(mm(2.5), mm(4.0)),
            end: Point::new(mm(10.0), mm(2.0)),
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(1),
        });
        let r = check(&b);
        assert!(!kinds(&r).contains(&IssueKind::PadEntry), "{r:#?}");
    }

    /// A 45° entry into a long rectangular pad: fine with the end well inside, an overhang
    /// near the corner. The old projected-silhouette test passed both.
    #[test]
    fn oblique_pad_entry_near_a_corner_overhangs() {
        let mut b = board();
        b.pads[0].shape = PadShape::Rect {
            w: mm(1.6),
            h: mm(0.6),
        };
        let entry = |x: f64, y: f64| Track {
            start: Point::new(mm(x), mm(y)),
            end: Point::new(mm(x + 2.0), mm(y + 2.0)),
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(1),
        };
        // Cross-section ends (0.63, 0.27) and (0.77, 0.13) from the centre: on the pad.
        b.tracks = vec![entry(2.7, 2.2)];
        assert!(!kinds(&check(&b)).contains(&IssueKind::PadEntry));
        // (0.68, 0.32): 0.02 mm beyond the long edge.
        b.tracks = vec![entry(2.75, 2.25)];
        let r = check(&b);
        let issue = r.issues.iter().find(|i| i.kind == IssueKind::PadEntry);
        let issue = issue.unwrap_or_else(|| panic!("{r:#?}"));
        assert!((issue.measured - mm(0.0207)).abs() < 1_000, "{issue:?}");
        assert_eq!(issue.at, Point::new(mm(2.75), mm(2.25)));
    }

    /// A track wider than its pad cannot help overhanging it: only off-centre is reported.
    #[test]
    fn track_wider_than_its_pad_may_enter_centred() {
        let mut b = board();
        b.pads[0].shape = PadShape::Rect {
            w: mm(1.0),
            h: mm(0.3),
        };
        let entry = |y: f64| Track {
            start: Point::new(mm(2.0), mm(y)),
            end: Point::new(mm(5.0), mm(y)),
            width: mm(0.5),
            layer: LayerId(0),
            net: NetId(1),
        };
        b.tracks = vec![entry(2.0)];
        assert!(!kinds(&check(&b)).contains(&IssueKind::PadEntry));
        b.tracks = vec![entry(2.1)];
        assert!(kinds(&check(&b)).contains(&IssueKind::PadEntry));
    }

    /// Pad drills (from `.kicad_pcb`) count for hole spacing, also against the pad's own net;
    /// without a drill (DSN) nothing is checked.
    #[test]
    fn via_too_close_to_a_pad_hole() {
        let mut b = board();
        b.pads[3] = Pad {
            name: None,
            at: Point::new(mm(10.0), mm(6.0)),
            shape: PadShape::Circle { d: mm(1.6) },
            layers: vec![LayerId(0), LayerId(1)],
            net: Some(NetId(2)),
            drill: Some(mm(1.0)),
            clearance: None,
        };
        // Wall to wall: 0.85 - (1.0 + 0.3) / 2 = 0.2 mm < 0.25.
        b.vias = vec![via(10.85, 6.0, 2)];
        let r = check(&b);
        let issue = r.issues.iter().find(|i| i.kind == IssueKind::HoleSpacing);
        let issue = issue.unwrap_or_else(|| panic!("{r:#?}"));
        assert!((issue.measured - mm(0.2)).abs() <= 1, "{issue:?}");
        assert!(!r.is_clean());
        // 1.0 mm away: 0.35 mm, fine.
        b.vias[0].at = Point::new(mm(11.0), mm(6.0));
        assert!(!kinds(&check(&b)).contains(&IssueKind::HoleSpacing));
        // Unknown drill: not checked.
        b.pads[3].drill = None;
        b.vias[0].at = Point::new(mm(10.85), mm(6.0));
        assert!(!kinds(&check(&b)).contains(&IssueKind::HoleSpacing));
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
