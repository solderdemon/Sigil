//! Copper planes (zones, pours) and the copper that is really left of them.
//!
//! A [`Plane`] is only an outline: the CAD program fills it around everything else on the
//! layer. [`Fill`] computes that: the area of the plane minus the clearance around copper of
//! other nets, as the parts a minimum-width pen can draw. Two pads of the net are joined
//! by the plane only if they touch the same part.

use crate::{
    board::{Board, LayerId, LayerKind, NetId, Pad, PadShape},
    geom::{Point, Rect, point_in_polygon, point_segment_distance},
    units::{NM_PER_MM, Nm},
};

/// An area of `layer` to be filled with copper of `net`.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Plane {
    pub net: NetId,
    pub layer: LayerId,
    /// Polygon, closed implicitly.
    pub outline: Vec<Point>,
    /// Polygons cut out of the area.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub holes: Vec<Vec<Point>>,
}

impl Plane {
    fn rings(&self) -> impl Iterator<Item = &Vec<Point>> {
        std::iter::once(&self.outline).chain(&self.holes)
    }

    fn contains(&self, p: Point) -> bool {
        point_in_polygon(p, &self.outline) && !self.holes.iter().any(|h| point_in_polygon(p, h))
    }

    fn bbox(&self) -> Option<Rect> {
        bbox(&self.outline)
    }

    /// Area of the outline (nm²).
    fn area(&self) -> f64 {
        let o = &self.outline;
        (0..o.len())
            .map(|i| {
                let (p, q) = (o[i], o[(i + 1) % o.len()]);
                p.x as f64 * q.y as f64 - q.x as f64 * p.y as f64
            })
            .sum::<f64>()
            .abs()
            / 2.0
    }
}

fn bbox(pts: &[Point]) -> Option<Rect> {
    let &first = pts.first()?;
    let mut r = Rect::new(first, first);
    for p in pts {
        r.min = Point::new(r.min.x.min(p.x), r.min.y.min(p.y));
        r.max = Point::new(r.max.x.max(p.x), r.max.y.max(p.y));
    }
    Some(r)
}

/// Narrowest copper a fill may have (KiCad's default zone minimum width). A DSN does not
/// carry the zone's own value.
pub const MIN_FILL_WIDTH: Nm = NM_PER_MM / 4;
/// Distance between the samples of a fill …
const STEP: Nm = NM_PER_MM / 10;
/// … made coarser where a plane would need more of them than this.
const MAX_SAMPLES: f64 = 4e6;
/// Share of the board from which on zones make a layer a plane ([`Board::zone_layers`]).
const FULL_ZONE: f64 = 0.75;
/// Samples per axis to measure it.
const SHARE_SAMPLES: Nm = 64;
/// Label of a sample without copper.
const EMPTY: u32 = u32::MAX;

/// The copper of one plane, sampled: where a round pen of [`MIN_FILL_WIDTH`] can be without
/// coming too close to copper of other nets, keep-outs or the board edge, split into
/// connected parts. Errs on the side of *less* copper: a neck may be missed, never invented.
///
/// A DSN says nothing about how a zone is filled, so this assumes KiCad's defaults: the
/// gaps `plane_clearance` and `thermal_gap` of the design rules, pads joined by four
/// spokes ([`Self::spokes`]), vias joined solid. Where planes of different
/// nets overlap, the smaller one is on top.
#[derive(Debug, Clone)]
pub struct Fill {
    pub net: NetId,
    pub layer: LayerId,
    origin: Point,
    step: Nm,
    nx: i64,
    ny: i64,
    label: Vec<u32>,
    /// Samples per part.
    sizes: Vec<usize>,
}

impl Fill {
    /// The copper of `board.planes[index]` with everything now on the board.
    pub fn new(board: &Board, index: usize) -> Self {
        let plane = &board.planes[index];
        let (net, layer) = (plane.net, plane.layer);
        let area = plane.bbox().unwrap_or_default();
        let samples = area.width() as f64 * area.height() as f64 / (STEP * STEP) as f64;
        let step = (STEP as f64 * (samples / MAX_SAMPLES).sqrt().max(1.0)).ceil() as Nm;
        let mut fill = Self {
            net,
            layer,
            origin: area.min,
            step,
            nx: area.width() / step + 1,
            ny: area.height() / step + 1,
            label: Vec::new(),
            sizes: Vec::new(),
        };
        // Samples inside the outline and the board; then take away what is too close to
        // something. `reach`: the pen moves on straight lines between samples, so these
        // keep a little more than the distance itself (as `RoutingGrid::track_keepout`).
        let mut open = vec![false; (fill.nx * fill.ny) as usize];
        fill.add_inside(&mut open, std::iter::once(&plane.outline));
        for hole in &plane.holes {
            let mut in_hole = vec![false; open.len()];
            fill.add_inside(&mut in_hole, std::iter::once(hole));
            open.iter_mut().zip(in_hole).for_each(|(o, h)| *o &= !h);
        }
        if board.boundary.len() >= 3 {
            let mut on_board = vec![false; open.len()];
            let polys = std::iter::once(&board.boundary)
                .chain(board.extra_boundaries.iter().filter(|b| b.len() >= 3));
            fill.add_inside(&mut on_board, polys);
            open.iter_mut().zip(on_board).for_each(|(o, b)| *o &= b);
        }
        let reach = |d: Nm| ((d + MIN_FILL_WIDTH / 2) as f64).hypot(step as f64 / 2.0);
        for ring in plane.rings() {
            fill.clear_ring(&mut open, ring, reach(0));
        }
        for edge in board.boundaries() {
            fill.clear_ring(&mut open, &edge, reach(board.rules.edge_clearance));
        }

        let own = board.clearance_of(net).max(board.rules.plane_clearance);
        let clearance = |n: NetId| board.clearance_of(n).max(own);
        for p in &board.pads {
            if p.layers.contains(&layer) {
                let d = reach(if p.net == Some(net) {
                    board.rules.thermal_gap
                } else {
                    board.pad_clearance(p).max(own)
                });
                fill.clear(&mut open, p.shape.bbox(p.at), d, |q| {
                    p.shape.distance(p.at, q)
                });
            }
        }
        for t in board.tracks.iter().filter(|t| t.net != net) {
            if t.layer == layer {
                let d = reach(clearance(t.net) + t.width / 2);
                fill.clear_segment(&mut open, t.start, t.end, d);
            }
        }
        for v in board.vias.iter().filter(|v| v.net != net) {
            if (v.from.0.min(v.to.0)..=v.from.0.max(v.to.0)).contains(&layer.0) {
                let d = reach(board.via_clearance(v).max(own) + v.diameter / 2);
                fill.clear_segment(&mut open, v.at, v.at, d);
            }
        }
        for k in &board.keepouts {
            if let Some(b) = k.bbox().filter(|_| k.tracks && k.on_layer(layer)) {
                let d = reach(k.clearance(&board.rules).max(own));
                if k.outline.len() < 3 {
                    fill.clear(&mut open, b, d, |q| k.distance(q, q));
                    continue;
                }
                // As `Keepout::distance`, but an edge is only looked at from near it: a cut-out
                // can go around the whole board.
                let mut inside = vec![false; open.len()];
                fill.add_inside(&mut inside, std::iter::once(&k.outline));
                for hole in &k.holes {
                    let mut in_hole = vec![false; open.len()];
                    fill.add_inside(&mut in_hole, std::iter::once(hole));
                    inside.iter_mut().zip(in_hole).for_each(|(i, h)| *i &= !h);
                }
                open.iter_mut().zip(inside).for_each(|(o, i)| *o &= !i);
                for ring in std::iter::once(&k.outline).chain(&k.holes) {
                    fill.clear_ring(&mut open, ring, d + k.grow as f64);
                }
            }
        }
        let rank = |i: usize| (board.planes[i].area(), i);
        for (i, other) in board.planes.iter().enumerate() {
            if other.layer != layer || other.net == net || rank(i) > rank(index) {
                continue;
            }
            if let Some(b) = other.bbox() {
                let d = reach(clearance(other.net));
                fill.clear(
                    &mut open,
                    b,
                    0.5,
                    |q| {
                        if other.contains(q) { 0.0 } else { 1.0 }
                    },
                );
                for ring in other.rings() {
                    fill.clear_ring(&mut open, ring, d);
                }
            }
        }
        fill.find_parts(&open);
        fill
    }

    /// The fills of every plane of `board`, on every layer.
    pub fn all(board: &Board) -> Vec<Self> {
        (0..board.planes.len())
            .map(|i| Self::new(board, i))
            .collect()
    }

    /// The fills on layers that are planes ([`LayerKind::Plane`]): no tracks go there, so
    /// routing cannot cut them up as it does a pour on a signal layer.
    pub fn on_plane_layers(board: &Board) -> Vec<Self> {
        Self::on_layers(board, |l| board.is_plane_layer(l))
    }

    /// The fills on the layers that `wanted` picks, in the order of `board.planes`.
    pub fn on_layers(board: &Board, wanted: impl Fn(LayerId) -> bool) -> Vec<Self> {
        (0..board.planes.len())
            .filter(|&i| wanted(board.planes[i].layer))
            .map(|i| Self::new(board, i))
            .collect()
    }

    /// Distance between the samples.
    pub fn step(&self) -> Nm {
        self.step
    }

    /// Number of separate parts.
    pub fn parts(&self) -> usize {
        self.sizes.len()
    }

    /// The biggest part.
    pub fn main_part(&self) -> Option<usize> {
        (0..self.sizes.len()).max_by_key(|&k| (self.sizes[k], std::cmp::Reverse(k)))
    }

    /// The part with copper at (the sample nearest to) `p`.
    pub fn part_at(&self, p: Point) -> Option<usize> {
        let half = self.step / 2;
        let x = (p.x - self.origin.x + half).div_euclid(self.step);
        let y = (p.y - self.origin.y + half).div_euclid(self.step);
        if !(0..self.nx).contains(&x) || !(0..self.ny).contains(&y) {
            return None;
        }
        let l = self.label[(y * self.nx + x) as usize];
        (l != EMPTY).then_some(l as usize)
    }

    /// Is `p` on copper of the fill (not only the centre of the pen, as [`Self::part_at`])?
    pub fn covers(&self, p: Point) -> bool {
        !self.parts_around(p).is_empty()
    }

    /// The parts whose copper is at `p`.
    pub fn parts_around(&self, p: Point) -> Vec<usize> {
        let r = MIN_FILL_WIDTH / 2;
        let d = |q: Point| ((q.x - p.x) as f64).hypot((q.y - p.y) as f64) - r as f64;
        self.parts_in(Rect::from_center(p, 0, 0).inflate(r), d)
    }

    /// The parts that the thermal spokes of `pad` (of the plane's net, on its layer) reach:
    /// `(part, end of the spoke)` of every spoke that ends in copper, so up to four
    /// (see [`spoke_point`]). As in KiCad, the copper has to be where the gap ends; the point
    /// given is the nearest sample to that.
    pub fn spokes(&self, pad: &Pad, thermal_gap: Nm) -> Vec<(usize, Point)> {
        // The copper reaches half a pen farther than the samples, and these are up to a step
        // and a half away from where the pen could be in a corner.
        let reach = MIN_FILL_WIDTH / 2 + self.step * 3 / 2;
        (0..4)
            .filter_map(|dir| {
                let end = spoke_point(pad, dir, thermal_gap);
                let mut best: Option<(f64, usize, Point)> = None;
                self.for_each_near(Rect::from_center(end, 0, 0).inflate(reach), 0.0, |i, p| {
                    let d = ((p.x - end.x) as f64).hypot((p.y - end.y) as f64);
                    if self.label[i] != EMPTY && d <= reach as f64 && best.is_none_or(|b| d < b.0) {
                        best = Some((d, self.label[i] as usize, p));
                    }
                });
                best.map(|(_, part, p)| (part, p))
            })
            .collect()
    }

    /// Parts that reach into a shape of the plane's net with bounding box `b`; `distance`
    /// is the distance of a point to the shape (`<= 0` inside).
    pub fn parts_in(&self, b: Rect, distance: impl Fn(Point) -> f64) -> Vec<usize> {
        let mut out = Vec::new();
        self.for_each_near(b, 0.0, |i, p| {
            let l = self.label[i];
            if l != EMPTY && !out.contains(&(l as usize)) && distance(p) <= 0.0 {
                out.push(l as usize);
            }
        });
        out
    }

    /// Open the samples inside the even-odd union of `rings`, a row at a time.
    fn add_inside<'a>(&self, open: &mut [bool], rings: impl Iterator<Item = &'a Vec<Point>>) {
        let edges: Vec<(Point, Point)> = rings
            .flat_map(|r| (0..r.len()).map(move |i| (r[i], r[(i + 1) % r.len()])))
            .collect();
        let mut xs: Vec<f64> = Vec::new();
        for y in 0..self.ny {
            let py = self.origin.y + y * self.step;
            xs.clear();
            xs.extend(
                edges
                    .iter()
                    .filter(|(a, b)| (a.y > py) != (b.y > py))
                    .map(|(a, b)| {
                        let t = (py - a.y) as f64 / (b.y - a.y) as f64;
                        a.x as f64 + t * (b.x - a.x) as f64
                    }),
            );
            xs.sort_unstable_by(f64::total_cmp);
            let sample = |x: f64| (x - self.origin.x as f64) / self.step as f64;
            for pair in xs.chunks_exact(2) {
                let from = sample(pair[0]).ceil().max(0.0) as i64;
                let to = (sample(pair[1]).floor() as i64).min(self.nx - 1);
                for x in from..=to {
                    open[(y * self.nx + x) as usize] = true;
                }
            }
        }
    }

    /// Close the samples closer than `d` to a shape with bounding box `b`.
    fn clear(&self, open: &mut [bool], b: Rect, d: f64, distance: impl Fn(Point) -> f64) {
        self.for_each_near(b, d, |i, p| {
            if open[i] && distance(p) < d {
                open[i] = false;
            }
        });
    }

    fn clear_segment(&self, open: &mut [bool], a: Point, b: Point, d: f64) {
        let r = Rect::new(
            Point::new(a.x.min(b.x), a.y.min(b.y)),
            Point::new(a.x.max(b.x), a.y.max(b.y)),
        );
        self.clear(open, r, d, |q| point_segment_distance(q, a, b));
    }

    fn clear_ring(&self, open: &mut [bool], ring: &[Point], d: f64) {
        for i in 0..ring.len() {
            self.clear_segment(open, ring[i], ring[(i + 1) % ring.len()], d);
        }
    }

    /// `f(index, position)` of every sample in `b` grown by `d`.
    fn for_each_near(&self, b: Rect, d: f64, mut f: impl FnMut(usize, Point)) {
        let b = b.inflate(d.ceil() as Nm);
        let s = self.step;
        let first = |v: Nm, o: Nm| (v - o + s - 1).div_euclid(s).max(0);
        let (x0, y0) = (first(b.min.x, self.origin.x), first(b.min.y, self.origin.y));
        let x1 = (b.max.x - self.origin.x).div_euclid(s).min(self.nx - 1);
        let y1 = (b.max.y - self.origin.y).div_euclid(s).min(self.ny - 1);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let p = Point::new(self.origin.x + x * s, self.origin.y + y * s);
                f((y * self.nx + x) as usize, p);
            }
        }
    }

    /// Label the 4-connected parts of `open`.
    fn find_parts(&mut self, open: &[bool]) {
        self.label = vec![EMPTY; open.len()];
        let mut stack: Vec<usize> = Vec::new();
        let nx = self.nx as usize;
        for start in 0..open.len() {
            if !open[start] || self.label[start] != EMPTY {
                continue;
            }
            let part = self.sizes.len() as u32;
            self.sizes.push(0);
            self.label[start] = part;
            stack.push(start);
            while let Some(i) = stack.pop() {
                self.sizes[part as usize] += 1;
                let x = i % nx;
                let near = [
                    (x > 0).then(|| i - 1),
                    (x + 1 < nx).then(|| i + 1),
                    i.checked_sub(nx),
                    (i + nx < open.len()).then(|| i + nx),
                ];
                for n in near.into_iter().flatten() {
                    if open[n] && self.label[n] == EMPTY {
                        self.label[n] = part;
                        stack.push(n);
                    }
                }
            }
        }
    }
}

/// The point of spoke `dir` (`0..4`, the opposite one is `dir ^ 2`) of `pad` that is `beyond`
/// the edge of the pad. As in KiCad, the spokes of round pads are diagonal, those of all
/// others go along the axes.
pub(crate) fn spoke_point(pad: &Pad, dir: usize, beyond: Nm) -> Point {
    let ((dx, dy), scale) = match pad.shape {
        PadShape::Circle { .. } => (
            [(1, 1), (-1, 1), (-1, -1), (1, -1)][dir],
            std::f64::consts::FRAC_1_SQRT_2,
        ),
        _ => ([(1, 0), (0, 1), (-1, 0), (0, -1)][dir], 1.0),
    };
    let along = |reach: Nm| ((reach + beyond) as f64 * scale).round() as Nm;
    Point::new(
        pad.at.x + dx * along(pad.reach((dx, 0))),
        pad.at.y + dy * along(pad.reach((0, dy))),
    )
}

impl Board {
    /// Is `l` a power or ground plane ([`LayerKind::Plane`]), closed to tracks?
    pub fn is_plane_layer(&self, l: LayerId) -> bool {
        self.layers
            .get(l.0 as usize)
            .is_some_and(|l| l.kind == LayerKind::Plane)
    }

    /// Inner signal layers that zones fill: planes in all but the name. KiCad marks every
    /// layer `signal` unless told otherwise, so the type alone does not find them. On real
    /// boards a zone covers either nearly all of an inner layer or a small patch of it.
    pub fn zone_layers(&self) -> Vec<LayerId> {
        let outer = [0, self.layers.len().saturating_sub(1)];
        (self.layers.iter().enumerate())
            .filter(|(i, l)| l.kind == LayerKind::Signal && !outer.contains(i))
            .map(|(_, l)| l.id)
            .filter(|&l| self.zone_share(l) >= FULL_ZONE)
            .collect()
    }

    /// Share of the board that the outlines of the zones on `layer` cover together.
    fn zone_share(&self, layer: LayerId) -> f64 {
        let zones: Vec<&Plane> = self.planes.iter().filter(|p| p.layer == layer).collect();
        if zones.is_empty() {
            return 0.0;
        }
        let (mut on_board, mut covered) = (0u32, 0u32);
        let at = |min: Nm, size: Nm, i: Nm| min + size * (2 * i + 1) / (2 * SHARE_SAMPLES);
        for i in 0..SHARE_SAMPLES * SHARE_SAMPLES {
            let p = Point::new(
                at(self.outline.min.x, self.outline.width(), i % SHARE_SAMPLES),
                at(self.outline.min.y, self.outline.height(), i / SHARE_SAMPLES),
            );
            if !self.contains_point(p) {
                continue;
            }
            on_board += 1;
            covered += u32::from(zones.iter().any(|z| z.contains(p)));
        }
        f64::from(covered) / f64::from(on_board.max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        board::{Net, Track, Via},
        units::mm,
    };

    fn p(x: f64, y: f64) -> Point {
        Point::new(mm(x), mm(y))
    }

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<Point> {
        vec![p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)]
    }

    fn board() -> Board {
        let mut b = Board::with_signal_layers(Rect::new(p(0.0, 0.0), p(20.0, 10.0)), 1);
        b.nets = vec![Net::new(NetId(1), "GND"), Net::new(NetId(2), "A")];
        b.rules.plane_clearance = mm(0.2);
        b.planes = vec![Plane {
            net: NetId(1),
            layer: LayerId(0),
            outline: rect(0.0, 0.0, 20.0, 10.0),
            holes: vec![],
        }];
        b
    }

    fn wall(y1: f64) -> Track {
        Track {
            start: p(10.0, 0.0),
            end: p(10.0, y1),
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(2),
        }
    }

    #[test]
    fn foreign_copper_cuts_the_fill() {
        let mut b = board();
        assert_eq!(Fill::new(&b, 0).parts(), 1);
        // A foreign track from edge to edge: two halves.
        b.tracks = vec![wall(10.0)];
        let f = Fill::new(&b, 0);
        assert_eq!(f.parts(), 2);
        assert_ne!(f.part_at(p(5.0, 5.0)), f.part_at(p(15.0, 5.0)));
        assert_eq!(f.part_at(p(10.2, 5.0)), None);
        // Its own net does not cut it.
        b.tracks[0].net = NetId(1);
        assert_eq!(Fill::new(&b, 0).parts(), 1);
    }

    /// The neck between the track's end and the board edge must hold the minimum width:
    /// end cap 0.1 + clearance 0.2 + neck + edge clearance 0.3.
    #[test]
    fn necks_thinner_than_the_minimum_do_not_connect() {
        let mut b = board();
        b.tracks = vec![wall(10.0 - 0.6 - 0.2)];
        assert_eq!(Fill::new(&b, 0).parts(), 2);
        b.tracks = vec![wall(10.0 - 0.6 - 0.5)];
        assert_eq!(Fill::new(&b, 0).parts(), 1);
    }

    #[test]
    fn holes_and_smaller_planes_are_cut_out() {
        let mut b = board();
        b.planes[0].holes = vec![rect(2.0, 2.0, 4.0, 4.0)];
        b.planes.push(Plane {
            net: NetId(2),
            layer: LayerId(0),
            outline: rect(12.0, 2.0, 16.0, 8.0),
            holes: vec![],
        });
        let (gnd, a) = (Fill::new(&b, 0), Fill::new(&b, 1));
        assert_eq!(gnd.part_at(p(3.0, 3.0)), None);
        assert_eq!(gnd.part_at(p(14.0, 5.0)), None);
        assert_eq!(gnd.part_at(p(8.0, 5.0)), Some(0));
        assert_eq!(a.part_at(p(14.0, 5.0)), Some(0));
        assert_eq!(a.part_at(p(8.0, 5.0)), None);
    }

    /// A pad needs copper past its thermal gap, and foreign pads close by take it away.
    #[test]
    fn thermal_spokes_need_room() {
        let mut b = board();
        let pad = |x: f64, y: f64, net: u32| Pad {
            name: None,
            at: p(x, y),
            shape: crate::PadShape::Rect {
                w: mm(1.6),
                h: mm(1.6),
            },
            layers: vec![LayerId(0)],
            net: Some(NetId(net)),
            drill: None,
            clearance: None,
        };
        b.rules.plane_clearance = mm(0.5);
        b.pads = vec![pad(10.0, 5.0, 1)];
        let f = Fill::new(&b, 0);
        assert_eq!(f.part_at(p(11.2, 5.0)), None);
        assert_eq!(f.spokes(&b.pads[0], b.rules.thermal_gap).len(), 4);
        for (dx, dy) in [(2.54, 0.0), (-2.54, 0.0), (0.0, 2.54)] {
            b.pads.push(pad(10.0 + dx, 5.0 + dy, 2));
        }
        let f = Fill::new(&b, 0);
        assert_eq!(f.spokes(&b.pads[0], b.rules.thermal_gap).len(), 1);
        b.pads.push(pad(10.0, 5.0 - 2.54, 2));
        let f = Fill::new(&b, 0);
        assert!(f.spokes(&b.pads[0], b.rules.thermal_gap).is_empty());
        // The spokes of a round pad go between its neighbours.
        b.pads[0].shape = crate::PadShape::Circle { d: mm(1.6) };
        let f = Fill::new(&b, 0);
        assert_eq!(f.spokes(&b.pads[0], b.rules.thermal_gap).len(), 4);
    }

    #[test]
    fn vias_are_foreign_on_every_layer_they_span() {
        let mut b = board();
        b.vias = vec![Via {
            at: p(5.0, 5.0),
            diameter: mm(0.6),
            drill: mm(0.3),
            from: LayerId(0),
            to: LayerId(0),
            net: NetId(2),
        }];
        let f = Fill::new(&b, 0);
        // Ring 0.3 + clearance 0.2 + half the pen 0.125.
        assert_eq!(f.part_at(p(5.6, 5.0)), None);
        assert_eq!(f.part_at(p(5.7, 5.0)), Some(0));
        b.vias[0].net = NetId(1);
        let f = Fill::new(&b, 0);
        assert_eq!(
            f.parts_in(Rect::from_center(p(5.0, 5.0), 0, 0), |_| 0.0),
            [0]
        );
    }

    /// An inner signal layer is a plane when zones cover nearly all of it, one or several
    /// together; not an outer one, not with a patch, and not once it is marked as a plane.
    #[test]
    fn zones_that_fill_an_inner_layer_are_found() {
        let mut b = Board::with_signal_layers(
            Rect::new(Point::new(0, 0), Point::new(mm(20.0), mm(10.0))),
            4,
        );
        let zone = |layer, x0, x1| Plane {
            net: NetId(1),
            layer: LayerId(layer),
            outline: rect(x0, 0.0, x1, 10.0),
            holes: vec![],
        };
        b.planes = vec![
            zone(0, 0.0, 20.0),
            zone(1, 0.0, 9.0),
            zone(1, 11.0, 20.0),
            zone(2, 0.0, 9.0),
            zone(3, 0.0, 20.0),
        ];
        assert_eq!(b.zone_layers(), [LayerId(1)]);
        // The same zone twice does not count twice.
        b.planes.push(zone(2, 0.0, 9.0));
        assert_eq!(b.zone_layers(), [LayerId(1)]);
        // Only the board itself counts, not its bounding box.
        b.boundary = rect(0.0, 0.0, 10.0, 10.0);
        assert_eq!(b.zone_layers(), [LayerId(1), LayerId(2)]);
        b.layers[1].kind = LayerKind::Plane;
        assert_eq!(b.zone_layers(), [LayerId(2)]);
    }
}
