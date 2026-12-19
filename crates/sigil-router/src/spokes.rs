//! Post-pass: spokes for pads that other copper has cut off from a pour of their net.
//!
//! A pour on a signal layer is filled around the tracks, which may take the thermal spokes of
//! a pad ([`sigil_core::thermal`]). Where a pad is left with too few, its net gets what a
//! designer would draw:
//!
//! * a track that already leaves the pad across the pour is cut where it enters the copper.
//!   Nothing changes but that the joint has an end there, which is what KiCad looks for;
//! * else a short track from the pad into the pour, in a direction that is still free. It
//!   gets through gaps that the fill does not: the clearance of a track is smaller, and it
//!   can leave at any angle;
//! * where the copper around the pad is an island that tracks have cut off, a *bridge*: a
//!   short track from the pad across the island to the next copper of the pour that is
//!   joined to something, around corners if need be;
//! * where there is no room on this layer, a short track into a pour on another one, which
//!   KiCad counts, too;
//! * where that does not help either, a *stitch*: a via from the island to copper of the net on
//!   another layer.
//!
//! Only copper of the pad's own net is added, and not where it would push back the pour of
//! another net on a layer with tracks, so no fill changes; a stitch may go through a plane of
//! another net, if that cuts nothing off. A pad that cannot get all the spokes it needs is
//! left as it is.

use std::collections::{HashMap, HashSet, VecDeque};

use sigil_core::{
    Board, Fill, LayerId, Nm, Point, Rect, Track, Via,
    board::tracks_length,
    drc::ClearanceIndex,
    mm,
    plane::MIN_FILL_WIDTH,
    point_segment_distance,
    thermal::{self, Live, MIN_SPOKES, Thermal},
};

/// Directions tried for a new spoke.
const DIRECTIONS: usize = 16;
/// Two spokes in directions closer than this (degrees) are one.
const MIN_ANGLE: f64 = 40.0;

/// Steps of the lattice on which bridges are searched.
const STEPS: [(i64, i64); 8] = [
    (1, 0),
    (0, 1),
    (-1, 0),
    (0, -1),
    (1, 1),
    (-1, 1),
    (-1, -1),
    (1, -1),
];

/// How far from the edge of the pad a new spoke may end: not a long track for a spoke.
fn max_reach() -> Nm {
    mm(2.5)
}

/// The same for a bridge, and how far away a stitch may be.
fn max_bridge() -> Nm {
    mm(10.0)
}

/// Give the starved pads of `board` with `tracks` and `vias` their spokes; returns how many
/// pads that fixed. `board` holds the pads and the copper from before routing.
pub fn add_spokes(board: &Board, tracks: &mut Vec<Track>, vias: &mut Vec<Via>) -> usize {
    if board.planes.iter().all(|p| board.is_plane_layer(p.layer)) {
        return 0;
    }
    let mut routed = board.clone();
    let before = routed.tracks.len();
    routed.tracks.extend(tracks.iter().cloned());
    routed.vias.extend(vias.iter().cloned());
    let fills = Fill::all(&routed);
    let mut change = changes(&routed, before, &fills, true);
    if change.pierced {
        let cut_off = |c: &Changes| {
            let mut b = routed.clone();
            b.vias.extend(c.vias.iter().cloned());
            sigil_core::drc::check(&b).unconnected
        };
        if cut_off(&change) > cut_off(&Changes::default()) {
            change = changes(&routed, before, &fills, false);
        }
    }
    for (i, p) in change.cuts {
        let (old, now) = (&routed.tracks[i], &mut tracks[i - before]);
        // Not if it was cut already, for the pad at its other end.
        if (now.start, now.end) == (old.start, old.end) {
            now.end = p;
            tracks.push(Track {
                start: p,
                ..old.clone()
            });
        }
    }
    tracks.extend(change.tracks);
    vias.extend(change.vias);
    change.fixed
}

/// What to do for all pads together.
#[derive(Default)]
struct Changes {
    /// Tracks to cut, with the point.
    cuts: Vec<(usize, Point)>,
    tracks: Vec<Track>,
    vias: Vec<Via>,
    /// Pads that get their spokes.
    fixed: usize,
    /// Whether one of the vias goes through a plane of another net.
    pierced: bool,
}

/// The first `before` tracks of `routed` were there before routing. `pierce`: stitches may go
/// through planes of other nets.
fn changes(routed: &Board, before: usize, fills: &[Fill], pierce: bool) -> Changes {
    let live = Live::new(routed, fills);
    let mut index = ClearanceIndex::new(routed);
    let mut all = Changes::default();
    let found = thermal::thermals(routed, fills, &live);
    let unseen = unseen(routed, fills, &found);
    for t in found.into_iter().chain(unseen) {
        let wanting = t.is_starved() || only_islands(&t);
        if !wanting && !doubtful(&t) {
            continue;
        }
        let view = View {
            board: routed,
            before,
            fills,
            live: &live,
            index: &index,
            stitches: &all.vias,
        };
        let plane = routed.is_plane_layer(fills[t.fill].layer);
        // No tracks on a plane layer, not even these.
        let here = wanting && !plane && has_spokes(&t);
        let flat = || here.then(|| view.on_this_layer(&t)).flatten();
        let stitched = || here.then(|| view.stitched(&t, pierce)).flatten();
        let recounted = || (here && t.is_starved()).then(|| view.recount(&t)).flatten();
        let elsewhere = || view.elsewhere(&t);
        // A via costs more than anything else here, so it comes after all that does without;
        // cuts that only make the count right come last.
        let new = flat()
            .or_else(elsewhere)
            .or_else(stitched)
            .or_else(recounted);
        let Some(new) = new else {
            continue;
        };
        for t in &new.tracks {
            index.insert_track(t);
        }
        for v in &new.vias {
            index.insert_via(v);
        }
        all.cuts.extend(new.cuts);
        all.tracks.extend(new.tracks);
        all.vias.extend(new.vias);
        all.pierced |= new.pierced;
        all.fixed += 1;
    }
    all
}

/// The routed board while spokes are looked for.
struct View<'a> {
    board: &'a Board,
    /// The first tracks, so many, were there before routing and stay whole.
    before: usize,
    fills: &'a [Fill],
    live: &'a Live,
    index: &'a ClearanceIndex<'a>,
    /// Vias added so far.
    stitches: &'a [Via],
}

/// Tracks to cut, with the point, and new tracks.
type Change = (Vec<(usize, Point)>, Vec<Track>);

/// Is the pad joined to copper that touches nothing else, and to no other? That does no harm,
/// the pad is connected on another layer, but KiCad reports some of these pads.
fn only_islands(t: &Thermal) -> bool {
    t.spokes.is_empty() && t.dead > 0
}

/// Does the count of the pad rest on spokes that KiCad may see otherwise: those shared with a
/// neighbour, and those into islands?
fn doubtful(t: &Thermal) -> bool {
    t.spokes.len() + t.tracks.len() < MIN_SPOKES
}

fn has_spokes(t: &Thermal) -> bool {
    t.spokes.len() + t.shared + t.dead > 0
}

/// The pads next to copper of a fill of their net into which we see no spoke, though KiCad, whose
/// fill is a little different, may see one: without any. `found`: those with spokes.
fn unseen(board: &Board, fills: &[Fill], found: &[Thermal]) -> Vec<Thermal> {
    let seen: HashSet<(usize, usize)> = found.iter().map(|t| (t.pad, t.fill)).collect();
    let mut out = Vec::new();
    for (f, fill) in fills.iter().enumerate() {
        let reach = board.rules.thermal_gap + MIN_FILL_WIDTH;
        for (k, pad) in board.pads.iter().enumerate() {
            if pad.net == Some(fill.net)
                && pad.layers.contains(&fill.layer)
                && !seen.contains(&(k, f))
                && !fill
                    .parts_in(pad.shape.bbox(pad.at).inflate(reach), |_| 0.0)
                    .is_empty()
            {
                out.push(Thermal {
                    pad: k,
                    fill: f,
                    spokes: Vec::new(),
                    dead: 0,
                    shared: 0,
                    tracks: Vec::new(),
                });
            }
        }
    }
    out
}

impl View<'_> {
    /// For a pad with no room for what it needs on the layer of the fill: KiCad counts tracks
    /// on every layer, if they end where the fill has copper, too. Cuts in tracks that are
    /// there, then short tracks from the pad into a pour of the net on a layer with room. The
    /// pad is joined better by them, though not on the layer in question.
    fn elsewhere(&self, t: &Thermal) -> Option<Changes> {
        let Self { board, fills, .. } = *self;
        let pad = &board.pads[t.pad];
        let counts = |t2: &Track| thermal::counts(board, fills, self.live, (t.pad, t.fill), t2);
        let own = |i: &usize| board.tracks[*i].net == fills[t.fill].net;
        let mut have = t.spokes.len();
        have += if has_spokes(t) {
            t.tracks.len()
        } else {
            (0..board.tracks.len())
                .filter(own)
                .filter(|&i| counts(&board.tracks[i]))
                .count()
        };
        let cuts: Vec<_> = (self.before..board.tracks.len())
            .filter(own)
            .filter(|&i| !counts(&board.tracks[i]))
            .filter(|&i| pad.layers.contains(&board.tracks[i].layer))
            .filter_map(|i| self.cut(t, i, true))
            .take(MIN_SPOKES.saturating_sub(have))
            .collect();
        have += cuts.len();
        let mut tracks: Vec<Track> = Vec::new();
        let others = fills.iter().enumerate().filter(|(f, o)| {
            *f != t.fill
                && o.net == fills[t.fill].net
                && pad.layers.contains(&o.layer)
                && !board.is_plane_layer(o.layer)
        });
        for (f, other) in others {
            let there = Thermal {
                fill: f,
                ..t.clone()
            };
            let good = |p: Point| {
                let stub = self.track(&there, pad.at, p);
                // Copper around the end on both layers: it must not dangle.
                counts(&stub) && self.live.at(fills, f, p) && other.covers(p)
            };
            let mut stubs = self.stubs(&there, good);
            stubs.truncate(MIN_SPOKES.saturating_sub(have));
            have += stubs.len();
            tracks.extend(stubs);
        }
        // Of a pad without spokes we only guess that it has one in KiCad: one more is enough.
        let wanted = if has_spokes(t) { MIN_SPOKES } else { 1 };
        (have >= wanted && !(cuts.is_empty() && tracks.is_empty())).then(|| Changes {
            cuts,
            tracks,
            ..Changes::default()
        })
    }

    /// Cuts and tracks on the layer of the fill that give the pad of `t` the spokes it needs.
    fn on_this_layer(&self, t: &Thermal) -> Option<Changes> {
        let (cuts, tracks) = self.spokes_for(t, &[]).or_else(|| self.bridged(t))?;
        Some(Changes {
            cuts,
            tracks,
            ..Changes::default()
        })
    }

    /// The same with vias from its islands to copper on other layers.
    fn stitched(&self, t: &Thermal, pierce: bool) -> Option<Changes> {
        // Stitch one island after the other until it is enough, that with most spokes first.
        let spokes =
            self.fills[t.fill].spokes(&self.board.pads[t.pad], self.board.rules.thermal_gap);
        let mut islands: Vec<(usize, usize)> = Vec::new();
        for (part, end) in spokes {
            match islands.iter_mut().find(|i| i.1 == part) {
                Some(i) => i.0 += 1,
                None if self.live.at(self.fills, t.fill, end) => {}
                None => islands.push((1, part)),
            }
        }
        islands.sort_by_key(|i| std::cmp::Reverse(i.0));
        let (mut vias, mut pierced, mut alive) = (Vec::new(), false, Vec::new());
        for (_, island) in islands {
            let Some((via, through)) = self.stitch(t, island, &vias, pierce) else {
                continue;
            };
            vias.push(via);
            pierced |= through;
            alive.push(island);
            if let Some((cuts, tracks)) = self.spokes_for(t, &alive) {
                return Some(Changes {
                    cuts,
                    tracks,
                    vias,
                    pierced,
                    ..Changes::default()
                });
            }
        }
        None
    }

    /// [`View::recounted`] as changes.
    fn recount(&self, t: &Thermal) -> Option<Changes> {
        let (cuts, tracks) = self.recounted(t)?;
        Some(Changes {
            cuts,
            tracks,
            ..Changes::default()
        })
    }

    /// For a pad that is joined well enough, but on another layer: what makes the spokes on
    /// this one count. A track that leaves the pad counts by where its next corner lies, so
    /// cutting it, which changes no copper, is enough if that makes
    ///
    /// * more tracks count, or
    /// * none, with at least [`MIN_SPOKES`] into islands, which count only without any other.
    ///
    /// Else a short track from the pad into its island, which then touches two things.
    fn recounted(&self, t: &Thermal) -> Option<Change> {
        let Self { board, fills, .. } = *self;
        let fill = &fills[t.fill];
        let pad = &board.pads[t.pad];
        let cut = |i: usize, wanted: bool| self.cut(t, i, wanted);
        let have = t.spokes.len() + t.shared + t.tracks.len();
        let more: Vec<_> = (self.before..board.tracks.len())
            .filter(|i| board.tracks[*i].net == fill.net && !t.tracks.contains(i))
            .filter(|&i| pad.layers.contains(&board.tracks[i].layer))
            .filter_map(|i| cut(i, true))
            .take(MIN_SPOKES - have)
            .collect();
        if have + more.len() >= MIN_SPOKES {
            return Some((more, Vec::new()));
        }
        if have == t.tracks.len() && t.dead >= MIN_SPOKES {
            let fewer = |&i: &usize| cut(i, false).filter(|_| i >= self.before);
            if let Some(cuts) = t.tracks.iter().map(fewer).collect() {
                return Some((cuts, Vec::new()));
            }
        }
        // One spoke into the island there is already, the track is the second. It may lie on
        // that spoke: a joint to copper that leads nowhere needs no other one.
        let spokes = fill.spokes(pad, board.rules.thermal_gap);
        let dead = |p: Point| {
            let part = fill.part_at(p);
            !self.live.at(fills, t.fill, p) && spokes.iter().any(|s| Some(s.0) == part)
        };
        let stub = self.stubs(t, dead).into_iter().next()?;
        Some((Vec::new(), vec![stub]))
    }

    /// Where to cut the track `i` so that it counts as a spoke of `t`, or does not.
    fn cut(&self, t: &Thermal, i: usize, wanted: bool) -> Option<(usize, Point)> {
        let track = &self.board.tracks[i];
        let (from, to) = match (self.on_pad(t, track.start), self.on_pad(t, track.end)) {
            (true, false) => (track.start, track.end),
            (false, true) => (track.end, track.start),
            _ => return None,
        };
        let counts = |p: Point| {
            let (start, end) = (from, p);
            let piece = Track {
                start,
                end,
                ..*track
            };
            thermal::counts(self.board, self.fills, self.live, (t.pad, t.fill), &piece)
        };
        let ok = |&p: &Point| !self.on_pad(t, p) && counts(p) == wanted;
        let mut at = along(from, to, self.fills[t.fill].step());
        at.find(ok).map(|p| (i, p))
    }

    /// Short straight tracks from the pad of `t` to the nearest points that are `good`, in all
    /// directions that are free, the shortest first.
    fn stubs(&self, t: &Thermal, good: impl Fn(Point) -> bool) -> Vec<Track> {
        let pad = &self.board.pads[t.pad];
        let step = self.fills[t.fill].step();
        let reach = half_side(pad) + max_reach();
        let mut free: Vec<Track> = (0..DIRECTIONS)
            .filter_map(|k| {
                let a = std::f64::consts::TAU * k as f64 / DIRECTIONS as f64;
                let far = Point::new(
                    pad.at.x + (a.cos() * reach as f64).round() as Nm,
                    pad.at.y + (a.sin() * reach as f64).round() as Nm,
                );
                let end = along(pad.at, far, step).find(|&p| !self.on_pad(t, p) && good(p))?;
                Some(self.track(t, pad.at, end)).filter(|s| self.fits(s))
            })
            .collect();
        free.sort_by_key(|s| tracks_length(std::slice::from_ref(s)));
        free
    }

    /// Cuts in tracks and new ones out of the pad of `t`, as many as it needs. The parts
    /// `alive` of the fill get a stitch.
    fn spokes_for(&self, t: &Thermal, alive: &[usize]) -> Option<Change> {
        if only_islands(t) && alive.is_empty() {
            return None;
        }
        let Self { board, fills, .. } = *self;
        let fill = &fills[t.fill];
        let pad = &board.pads[t.pad];
        let on_pad = |p: Point| self.on_pad(t, p);
        let live = |p: Point| {
            let part = fill.part_at(p);
            self.live.at(fills, t.fill, p) || part.is_some_and(|k| alive.contains(&k))
        };
        let spokes = fill.spokes(pad, board.rules.thermal_gap);
        let spokes: Vec<Point> = spokes.iter().map(|s| s.1).filter(|&p| live(p)).collect();
        let angle = |p: Point| direction(pad.at, p);
        // Directions in which the pad has copper on this layer.
        let mut taken: Vec<f64> = spokes.iter().map(|&p| angle(p)).collect();
        let mut have = spokes.len() + t.shared + t.tracks.len();
        if have >= MIN_SPOKES {
            return Some(Default::default());
        }
        let mut cuts = Vec::new();
        for (i, track) in board.tracks.iter().enumerate() {
            if track.net != fill.net || track.layer != fill.layer {
                continue;
            }
            let (from, to) = match (on_pad(track.start), on_pad(track.end)) {
                (true, false) => (track.start, track.end),
                (false, true) => (track.end, track.start),
                _ => continue,
            };
            taken.push(angle(to));
            if i < self.before || t.tracks.contains(&i) {
                continue;
            }
            let entry = along(from, to, fill.step()).find(|&p| !on_pad(p) && live(p));
            if let Some(p) = entry {
                cuts.push((i, p));
                have += 1;
            }
        }
        if have >= MIN_SPOKES {
            return Some((cuts, Vec::new()));
        }

        let mut stubs = Vec::new();
        for stub in self.stubs(t, live) {
            if have >= MIN_SPOKES {
                break;
            }
            let a = angle(stub.end);
            if taken.iter().all(|&b| apart(a, b)) {
                taken.push(a);
                stubs.push(stub);
                have += 1;
            }
        }
        (have >= MIN_SPOKES).then_some((cuts, stubs))
    }

    /// The island around the pad of `t` joined to the rest of the pour by a track.
    fn bridged(&self, t: &Thermal) -> Option<Change> {
        if t.dead == 0 {
            return None;
        }
        // The island comes alive with the bridge, and so do the spokes into it.
        let (bridge, spoke) = self.bridge(t)?;
        let now = t.spokes.len() + t.shared + t.tracks.len() + t.dead + spoke as usize;
        (now >= MIN_SPOKES).then_some((Vec::new(), bridge))
    }

    /// Is `p` on the pad of `t` or in the near half of its thermal gap?
    fn on_pad(&self, t: &Thermal, p: Point) -> bool {
        let pad = &self.board.pads[t.pad];
        pad.shape.distance(pad.at, p) < self.board.rules.thermal_gap as f64 / 2.0
    }

    /// A track of the net of `t` on the layer of its fill.
    fn track(&self, t: &Thermal, start: Point, end: Point) -> Track {
        let fill = &self.fills[t.fill];
        Track {
            start,
            end,
            width: self.board.track_width_of(fill.net),
            layer: fill.layer,
            net: fill.net,
        }
    }

    /// Does `s` keep its clearance, and is it too far from the pours of other nets to push
    /// them back?
    fn fits(&self, s: &Track) -> bool {
        let r = &self.board.rules;
        let reach = s.width / 2 + r.plane_clearance.max(r.clearance) + MIN_FILL_WIDTH;
        let others = || {
            let foreign = |f: &&Fill| f.layer == s.layer && f.net != s.net;
            self.fills.iter().filter(foreign).any(|f| {
                let near = |p: Point| {
                    let area = Rect::from_center(p, 0, 0).inflate(reach);
                    !f.parts_in(area, |_| 0.0).is_empty()
                };
                near(s.start) || near(s.end) || along(s.start, s.end, reach).any(near)
            })
        };
        self.index.track_fits(s) && !others()
    }

    /// The via nearest to the pad of `t` that joins the part `island` of its fill to copper of
    /// the net on another layer, and whether it goes through a plane of another net. `new`:
    /// vias that this pad gets already.
    fn stitch(&self, t: &Thermal, island: usize, new: &[Via], pierce: bool) -> Option<(Via, bool)> {
        let Self { board, fills, .. } = *self;
        let fill = &fills[t.fill];
        let pad = &board.pads[t.pad];
        let step = fill.step();
        let n = (half_side(pad) + max_bridge()) / step;
        let mut at: Vec<Point> = (-n..=n)
            .flat_map(|y| (-n..=n).map(move |x| (x, y)))
            .map(|(x, y)| Point::new(pad.at.x + x * step, pad.at.y + y * step))
            .filter(|&p| fill.part_at(p) == Some(island))
            .collect();
        at.sort_by_key(|p| {
            let (dx, dy) = ((p.x - pad.at.x) as i128, (p.y - pad.at.y) as i128);
            (dx * dx + dy * dy, p.x, p.y)
        });
        let size = board.via_of(fill.net);
        at.into_iter().find_map(|p| {
            let via = Via {
                at: p,
                diameter: size.diameter,
                drill: size.drill,
                from: LayerId(0),
                to: LayerId(board.copper_layer_count() as u8 - 1),
                net: fill.net,
            };
            let joins = self.joins(t, p);
            let pierced = joins.then(|| self.via_fits(&via, new, pierce)).flatten()?;
            Some((via, pierced))
        })
    }

    /// Is there copper of the net of `t` at `p` on another layer, other than that of the pad
    /// alone?
    fn joins(&self, t: &Thermal, p: Point) -> bool {
        let Self { board, fills, .. } = *self;
        let (net, layer) = (fills[t.fill].net, fills[t.fill].layer);
        let poured = (0..fills.len())
            .any(|f| fills[f].net == net && fills[f].layer != layer && self.live.at(fills, f, p));
        poured
            || board.tracks.iter().any(|s| {
                let near = || point_segment_distance(p, s.start, s.end) <= s.width as f64 / 2.0;
                s.net == net && s.layer != layer && near()
            })
    }

    /// Does `v` keep its distance from everything, also from pads and vias of its own net?
    /// `Some(true)` if it goes through a plane of another net, which only `pierce` allows.
    fn via_fits(&self, v: &Via, new: &[Via], pierce: bool) -> Option<bool> {
        let Self { board, fills, .. } = *self;
        let r = &board.rules;
        let layers = || (0..board.copper_layer_count()).map(|l| LayerId(l as u8));
        // As wide as a track on every layer.
        let clear = |l| {
            self.index.track_fits(&Track {
                start: v.at,
                end: v.at,
                width: v.diameter,
                layer: l,
                net: v.net,
            })
        };
        // The hole in a pad: exact where the input gives the drill, any net; else at most as
        // big as its ring allows (a DSN does not say), for pads of the via's own net.
        let hole = r.hole_to_hole + v.drill / 2 - r.min_annular_ring;
        let from_pad = hole.max(v.diameter / 2) as f64;
        let on_pad = |p: &sigil_core::Pad| match p.hole_reach(v.drill, r.hole_to_hole) {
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
        if kept_out
            || board.pads.iter().any(on_pad)
            || board
                .vias
                .iter()
                .chain(self.stitches)
                .chain(new)
                .any(too_close)
            || !layers().all(clear)
        {
            return None;
        }
        let zones = board.zone_layers();
        let reach = v.diameter / 2 + r.plane_clearance.max(r.clearance) + MIN_FILL_WIDTH;
        let area = Rect::from_center(v.at, 0, 0).inflate(reach);
        let mut pierced = false;
        for f in fills.iter().filter(|f| f.net != v.net) {
            if !f.parts_in(area, |_| 0.0).is_empty() {
                if !pierce || !(board.is_plane_layer(f.layer) || zones.contains(&f.layer)) {
                    return None;
                }
                pierced = true;
            }
        }
        Some(pierced)
    }

    /// The shortest way from the pad of `t` across its island to another part of the fill that
    /// touches something, on a lattice, straightened; and whether it counts as a spoke of the pad itself.
    fn bridge(&self, t: &Thermal) -> Option<(Vec<Track>, bool)> {
        let fill = &self.fills[t.fill];
        let pad = &self.board.pads[t.pad];
        let reach = half_side(pad) + max_bridge();
        let step = 2 * fill.step();
        let point = |(x, y): (i64, i64)| Point::new(pad.at.x + x * step, pad.at.y + y * step);
        let mut from: HashMap<(i64, i64), (i64, i64)> = HashMap::from([((0, 0), (0, 0))]);
        let mut queue = VecDeque::from([(0, 0)]);
        let mut goal = None;
        let spokes = fill.spokes(pad, self.board.rules.thermal_gap);
        let island: Vec<usize> = spokes.into_iter().map(|s| s.0).collect();
        // Breadth first, straight steps before diagonal ones: near enough to the shortest
        // way, which is straightened anyway.
        while let Some(at) = queue.pop_front() {
            let p = point(at);
            let part = self.live.used_part(self.fills, t.fill, p);
            if part.is_some_and(|k| !island.contains(&k)) {
                goal = Some(at);
                break;
            }
            for (dx, dy) in STEPS {
                let next = (at.0 + dx, at.1 + dy);
                let q = point(next);
                let far = (q.x - pad.at.x).abs().max((q.y - pad.at.y).abs());
                if far > reach || from.contains_key(&next) || !self.fits(&self.track(t, p, q)) {
                    continue;
                }
                from.insert(next, at);
                queue.push_back(next);
            }
        }
        let mut at = goal?;
        let mut way = vec![point(at)];
        while at != (0, 0) {
            at = from[&at];
            way.push(point(at));
        }
        way.reverse();

        // From each corner straight to the farthest point of the way that can be reached
        // without a turn sharper than 90°.
        let mut corners = vec![way[0]];
        let mut k = 0;
        while k + 1 < way.len() {
            let last = corners.len().checked_sub(2).map(|i| corners[i]);
            let ok = |&j: &usize| {
                let (p, q) = (way[k], way[j]);
                let turn = last.is_none_or(|a| {
                    let x = (p.x - a.x) as i128 * (q.x - p.x) as i128;
                    x + (p.y - a.y) as i128 * (q.y - p.y) as i128 >= 0
                });
                turn && self.fits(&self.track(t, p, q))
            };
            k = (k + 1..way.len()).rev().find(ok)?;
            corners.push(way[k]);
        }
        // An end where the first piece enters the copper: what KiCad takes for a spoke.
        let entry = along(corners[0], corners[1], fill.step())
            .find(|&p| !self.on_pad(t, p) && fill.covers(p));
        let spoke = entry.is_some() || fill.covers(corners[1]);
        if let Some(p) = entry {
            corners.insert(1, p);
        }
        let tracks = corners.windows(2).map(|w| self.track(t, w[0], w[1]));
        Some((tracks.collect(), spoke))
    }
}

/// The direction from `a` to `b`, in radians.
fn direction(a: Point, b: Point) -> f64 {
    ((b.y - a.y) as f64).atan2((b.x - a.x) as f64)
}

/// Are spokes in these directions two, not one?
fn apart(a: f64, b: f64) -> bool {
    let d = (a - b).abs();
    d.min(std::f64::consts::TAU - d) >= MIN_ANGLE.to_radians()
}

/// Half of the longer side of a pad.
fn half_side(pad: &sigil_core::Pad) -> Nm {
    let b = pad.shape.bbox(pad.at);
    b.width().max(b.height()) / 2
}

/// Points from `a` to `b`, at most `step` apart, without the ends.
fn along(a: Point, b: Point, step: Nm) -> impl Iterator<Item = Point> {
    let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
    let n = (dx.hypot(dy) / step as f64).ceil() as i64;
    (1..n).map(move |i| {
        let f = i as f64 / n as f64;
        Point::new(a.x + (dx * f).round() as Nm, a.y + (dy * f).round() as Nm)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_core::{LayerKind, Net, NetId, Pad, PadShape, Plane};

    fn p(x: f64, y: f64) -> Point {
        Point::new(mm(x), mm(y))
    }

    fn wall(a: Point, b: Point) -> Track {
        Track {
            start: a,
            end: b,
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(2),
        }
    }

    /// A GND pad and a second one far away in a GND pour.
    fn board() -> Board {
        let mut b = Board::with_signal_layers(Rect::new(p(0.0, 0.0), p(30.0, 20.0)), 1);
        b.nets = vec![Net::new(NetId(1), "GND"), Net::new(NetId(2), "A")];
        b.pads = [(10.0, 10.0), (25.0, 10.0)]
            .map(|(x, y)| Pad {
                name: None,
                at: p(x, y),
                shape: PadShape::Rect {
                    w: mm(1.6),
                    h: mm(1.6),
                },
                layers: vec![LayerId(0)],
                net: Some(NetId(1)),
                drill: None,
            })
            .to_vec();
        b.planes = vec![Plane {
            net: NetId(1),
            layer: LayerId(0),
            outline: vec![p(0.0, 0.0), p(30.0, 0.0), p(30.0, 20.0), p(0.0, 20.0)],
            holes: vec![],
        }];
        b
    }

    // Dangling walls are errors here, so the tests look at violations and warnings only.
    #[test]
    fn a_free_corner_gets_a_spoke() {
        // Three sides closed, the corners open.
        let walls = vec![
            wall(p(8.6, 9.5), p(8.6, 10.5)),
            wall(p(9.5, 8.6), p(10.5, 8.6)),
            wall(p(9.5, 11.4), p(10.5, 11.4)),
        ];
        let b = board();
        let mut tracks = walls.clone();
        assert_eq!(add_spokes(&b, &mut tracks, &mut Vec::new()), 1);
        assert_eq!(tracks.len(), walls.len() + 1);
        let mut routed = b;
        routed.tracks = tracks;
        let r = sigil_core::drc::check(&routed);
        assert!(r.violations.is_empty());
        assert_eq!(r.warnings(), 0, "{:?}", r.issues);
    }

    /// A ring of copper with a gap that a track fits through, but not the fill.
    fn ring(gap: f64) -> Vec<Track> {
        let (lo, hi) = (7.5, 12.5);
        vec![
            wall(p(lo, lo), p(hi, lo)),
            wall(p(hi, lo), p(hi, hi)),
            wall(p(hi, hi), p(lo + gap, hi)),
            wall(p(lo, hi), p(lo, lo)),
        ]
    }

    #[test]
    fn an_island_gets_a_bridge_through_a_gap() {
        let b = board();
        // Walls inside the ring leave the pad one spoke.
        let inner = [
            wall(p(8.6, 9.5), p(8.6, 10.5)),
            wall(p(9.5, 8.6), p(10.5, 8.6)),
            wall(p(11.4, 9.5), p(11.4, 10.5)),
        ];
        for (gap, bridged) in [(1.0, true), (0.5, false)] {
            let mut tracks = ring(gap);
            tracks.extend(inner.iter().cloned());
            let n = tracks.len();
            assert_eq!(add_spokes(&b, &mut tracks, &mut Vec::new()), 1, "gap {gap}");
            // Without a way out, a track into the island makes two spokes of one.
            let far = |t: &Track| p(10.0, 10.0).x - t.end.x > mm(2.5) || t.end.y > mm(12.5);
            assert_eq!(tracks[n..].iter().any(far), bridged, "{:?}", &tracks[n..]);
            let mut routed = b.clone();
            routed.tracks = tracks;
            let r = sigil_core::drc::check(&routed);
            assert!(r.violations.is_empty(), "{:?}", r.violations);
            assert_eq!(r.warnings(), 0, "{:?}", r.issues);
        }
    }

    /// A closed island around the first pad, and a plane of the net `second` on a second layer.
    /// `through`: the first pad is on both layers, as the two others are.
    fn with_island(second: u32, kind: LayerKind, through: bool) -> Board {
        let mut b = board();
        let mut layer = b.layers[0].clone();
        (layer.id, layer.kind) = (LayerId(1), kind);
        b.layers.push(layer);
        let plane = Plane {
            net: NetId(second),
            layer: LayerId(1),
            ..b.planes[0].clone()
        };
        b.planes.push(plane);
        // So that the copper outside the ring joins two pads.
        b.pads.push(Pad {
            at: p(25.0, 4.0),
            ..b.pads[1].clone()
        });
        for pad in &mut b.pads[!through as usize..] {
            pad.layers.push(LayerId(1));
        }
        b
    }

    /// The pad is on one layer only: nothing but a via leads out of the island.
    #[test]
    fn a_closed_island_gets_a_stitch() {
        let routed = |second: u32, kind: LayerKind| {
            let mut b = with_island(second, kind, false);
            let (mut tracks, mut vias) = (ring(0.0), Vec::new());
            let fixed = add_spokes(&b, &mut tracks, &mut vias);
            assert_eq!((fixed, tracks.len()), (vias.len(), 4));
            b.tracks = tracks;
            b.vias = vias;
            b
        };
        let b = routed(1, LayerKind::Signal);
        assert_eq!(b.vias.len(), 1);
        let r = sigil_core::drc::check(&b);
        assert!(r.violations.is_empty(), "{:?}", r.violations);
        assert_eq!(r.unconnected, 0);
        // Nothing of the net to stitch to.
        assert!(routed(2, LayerKind::Signal).vias.is_empty());
        assert!(routed(2, LayerKind::Plane).vias.is_empty());
    }

    /// The same island, but the pad is on both layers: tracks on the other one do, without a via.
    #[test]
    fn tracks_on_another_layer_come_before_a_stitch() {
        let mut b = with_island(1, LayerKind::Signal, true);
        let (mut tracks, mut vias) = (ring(0.0), Vec::new());
        assert_eq!(add_spokes(&b, &mut tracks, &mut vias), 1);
        assert!(vias.is_empty(), "{vias:?}");
        assert_eq!(tracks.len(), 4 + MIN_SPOKES);
        assert!(tracks[4..].iter().all(|t| t.layer == LayerId(1)));
        b.tracks = tracks;
        let r = sigil_core::drc::check(&b);
        assert!(r.violations.is_empty(), "{:?}", r.violations);
        assert_eq!((r.unconnected, r.warnings()), (0, 0), "{:?}", r.issues);
    }

    /// A pad with spokes into two closed islands, and a track of the net on the other layer:
    /// where it has its corner, over the pour, KiCad counts it, and then not the islands. A cut
    /// changes that, and no copper.
    #[test]
    fn a_track_on_another_layer_is_cut_so_that_the_count_is_right() {
        let mut b = board();
        let mut layer = b.layers[0].clone();
        layer.id = LayerId(1);
        b.layers.push(layer);
        b.pads.iter_mut().for_each(|p| p.layers.push(LayerId(1)));
        let below = Track {
            layer: LayerId(1),
            net: NetId(1),
            ..wall(p(10.0, 10.0), p(20.0, 10.0))
        };
        let mut tracks = ring(0.0);
        // No room for a via at the track.
        tracks.extend([9.55, 10.45].map(|y| Track {
            layer: LayerId(1),
            ..wall(p(8.0, y), p(21.0, y))
        }));
        tracks.push(wall(p(9.0, 8.6), p(11.0, 8.6)));
        tracks.push(wall(p(9.0, 11.4), p(11.0, 11.4)));
        tracks.push(below);
        let (n, length) = (tracks.len(), tracks_length(&tracks));
        let mut vias = Vec::new();
        assert_eq!(add_spokes(&b, &mut tracks, &mut vias), 1);
        assert_eq!((tracks.len(), vias.len()), (n + 1, 0));
        assert_eq!(tracks_length(&tracks), length);
        b.tracks = tracks;
        assert_eq!(sigil_core::drc::check(&b).warnings(), 0);
    }

    /// Walls leave the pad one spoke and no room for another. The second layer has room: a track
    /// there that ends over the copper of the first one counts, but only in a pour of the net.
    #[test]
    fn a_pad_without_room_gets_a_track_on_another_layer() {
        for pour in [true, false] {
            let mut b = board();
            let mut layer = b.layers[0].clone();
            layer.id = LayerId(1);
            b.layers.push(layer);
            b.pads.iter_mut().for_each(|p| p.layers.push(LayerId(1)));
            if pour {
                let plane = Plane {
                    layer: LayerId(1),
                    ..b.planes[0].clone()
                };
                b.planes.push(plane);
            }
            let mut tracks = vec![
                wall(p(8.6, 8.6), p(8.6, 11.4)),
                wall(p(8.6, 8.6), p(13.0, 8.6)),
                wall(p(8.6, 11.4), p(13.0, 11.4)),
            ];
            let mut vias = Vec::new();
            let fixed = add_spokes(&b, &mut tracks, &mut vias);
            assert_eq!((fixed, vias.len()), (pour as usize, 0));
            assert_eq!(tracks.len(), 3 + pour as usize);
            assert!(tracks[3..].iter().all(|t| t.layer == LayerId(1)));
            b.tracks = tracks;
            let r = sigil_core::drc::check(&b);
            assert!(r.violations.is_empty());
            assert_eq!(r.warnings(), !pour as usize, "{:?}", r.issues);
        }
    }

    #[test]
    fn pads_with_their_spokes_are_left_alone() {
        assert_eq!(add_spokes(&board(), &mut Vec::new(), &mut Vec::new()), 0);
    }
}
