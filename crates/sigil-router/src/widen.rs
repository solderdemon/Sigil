//! Geometric post-pass: supply tracks get wider where there is room.
//!
//! A net class has one width, which has to fit at the tightest place of the board, so supplies
//! mostly run far thinner than they could. For nets whose role is ground or power
//! ([`NetRole`]) every track grows as far as the clearance to other nets allows, up to
//! [`MAX_FACTOR`] times its width; long ones piece by piece, so that one tight place does not hold
//! back the rest. Nothing moves, so the connections stay as they are.

use std::collections::HashSet;

use sigil_core::{Board, NetId, NetRole, Nm, Point, Track, Via, drc::ClearanceIndex, mm};

/// Widths tried, as multiples of the width the track has.
const FACTORS: [f64; 5] = [MAX_FACTOR, 2.5, 2.0, 1.5, 1.25];
const MAX_FACTOR: f64 = 3.0;

/// Pieces of a track get no shorter than this.
fn min_piece() -> Nm {
    mm(2.0)
}

/// Widen the supply tracks of a routing result (`tracks`, `vias`: not yet on `board`), but for the
/// nets in `stay`. Returns how many of them grew.
pub fn widen(board: &Board, tracks: &mut Vec<Track>, vias: &[Via], stay: &HashSet<NetId>) -> usize {
    let is_supply = |t: &Track| {
        let role = board.net(t.net).map(|n| n.role);
        matches!(role, Some(NetRole::Ground | NetRole::Power)) && !stay.contains(&t.net)
    };
    let factors = |t: &Track| is_supply(t).then(|| FACTORS.to_vec());
    grow_all(board, tracks, vias, factors)
}

/// Give tracks that are narrower than their net asks for that width where there is room for it.
/// Otherwise like [`widen`].
pub fn to_class(
    board: &Board,
    tracks: &mut Vec<Track>,
    vias: &[Via],
    stay: &HashSet<NetId>,
) -> usize {
    let factors = |t: &Track| {
        let asked = board.track_width_of(t.net);
        let narrow = t.width < asked && !stay.contains(&t.net);
        narrow.then(|| vec![asked as f64 / t.width as f64])
    };
    grow_all(board, tracks, vias, factors)
}

/// Widen `tracks` by the first of their `factors` that fits; `None` = as it is.
fn grow_all(
    board: &Board,
    tracks: &mut Vec<Track>,
    vias: &[Via],
    factors: impl Fn(&Track) -> Option<Vec<f64>>,
) -> usize {
    if !tracks.iter().any(|t| factors(t).is_some()) {
        return 0;
    }
    let mut index = ClearanceIndex::new(board);
    for v in vias {
        index.insert_via(v);
    }
    let ids: Vec<usize> = tracks.iter().map(|t| index.insert_track(t)).collect();
    let mut grown = 0;
    let mut out: Vec<Track> = Vec::with_capacity(tracks.len());
    for (t, id) in tracks.drain(..).zip(ids) {
        let Some(factors) = factors(&t).filter(|_| t.start != t.end) else {
            out.push(t);
            continue;
        };
        let mut pieces: Vec<Track> = Vec::new();
        grow(&index, &t, &factors, &mut pieces);
        if pieces.iter().any(|p| p.width > t.width) {
            grown += 1;
            // The next supply has to keep clear of the new width.
            index.remove(id);
            for p in &pieces {
                index.insert_track(p);
            }
        }
        out.extend(pieces);
    }
    *tracks = out;
    grown
}

/// `t` as wide as it can be, in halves where not all of it can have the full width.
fn grow(index: &ClearanceIndex, t: &Track, factors: &[f64], out: &mut Vec<Track>) {
    let fits = |f: f64| {
        let wide = Track {
            width: (t.width as f64 * f).round() as Nm / 2 * 2,
            ..t.clone()
        };
        // Not wider than the pad it enters, unless it was before.
        let ok = index.track_fits(&wide) && index.overhung_pads(&wide) <= index.overhung_pads(t);
        ok.then_some(wide)
    };
    if let Some(wide) = factors.first().and_then(|&f| fits(f)) {
        return push(out, wide);
    }
    let (dx, dy) = (t.end.x - t.start.x, t.end.y - t.start.y);
    if (dx as f64).hypot(dy as f64) >= 2.0 * min_piece() as f64 {
        // On the line to the nanometre, for the axes and 45° alike.
        let half = if dx.abs() == dy.abs() {
            let h = dx.abs() / 2;
            Point::new(t.start.x + dx.signum() * h, t.start.y + dy.signum() * h)
        } else {
            Point::new(t.start.x + dx / 2, t.start.y + dy / 2)
        };
        let part = |start, end| Track {
            start,
            end,
            ..t.clone()
        };
        grow(index, &part(t.start, half), factors, out);
        grow(index, &part(half, t.end), factors, out);
        return;
    }
    push(
        out,
        (factors.iter())
            .find_map(|&f| fits(f))
            .unwrap_or_else(|| t.clone()),
    );
}

/// Add `t`, as one with the piece before it if they are of a width.
fn push(out: &mut Vec<Track>, t: Track) {
    match out.last_mut() {
        Some(p) if p.end == t.start && p.width == t.width => p.end = t.end,
        _ => out.push(t),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_core::{LayerId, Net, Pad, PadShape, Rect, drc};

    fn p(x: f64, y: f64) -> Point {
        Point::new(mm(x), mm(y))
    }

    /// A track of net 1 between two pads, past a pad of net 2.
    fn board(role: NetRole) -> (Board, Vec<Track>) {
        let area = Rect::new(Point::new(0, 0), p(40.0, 20.0));
        let mut b = Board::with_signal_layers(area, 2);
        b.nets = (1..=2)
            .map(|n| Net::new(NetId(n), format!("N{n}")))
            .collect();
        b.nets[0].role = role;
        for (x, y, net) in [(2.0, 5.0, 1), (34.0, 5.0, 1), (6.0, 5.9, 2)] {
            b.pads.push(Pad {
                name: None,
                at: p(x, y),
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
        let track = Track {
            start: p(2.0, 5.0),
            end: p(34.0, 5.0),
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(1),
        };
        (b, vec![track])
    }

    #[test]
    fn a_supply_grows_except_where_it_is_tight() {
        let (mut b, mut tracks) = board(NetRole::Power);
        b.rules.clearance = mm(0.2);
        assert_eq!(widen(&b, &mut tracks, &[], &HashSet::new()), 1);
        let widths: Vec<Nm> = tracks.iter().map(|t| t.width).collect();
        assert_eq!(widths.last(), Some(&mm(0.6)));
        assert!(widths.iter().any(|&w| w < mm(0.6)), "{widths:?}");
        assert_eq!(sigil_core::board::tracks_length(&tracks), mm(32.0));
        b.tracks = tracks;
        let r = drc::check(&b);
        assert!(r.is_clean() && r.issues.is_empty(), "{r:?}");
    }

    #[test]
    fn signals_keep_their_width() {
        let (b, mut tracks) = board(NetRole::Signal);
        let before = tracks.clone();
        assert_eq!(widen(&b, &mut tracks, &[], &HashSet::new()), 0);
        assert_eq!(tracks, before);
    }
}
