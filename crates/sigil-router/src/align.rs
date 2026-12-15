//! Where to put the grid's lines (ADR-0018).
//!
//! Between two pins there is often room for a track, but less than one grid step: whether a
//! grid line runs through that gap is then up to where the grid starts. [`grid_shift`] moves
//! the start so that as many of these gaps as possible stay open.

use sigil_core::{Board, LayerId, Nm, Point};

/// Something a track cannot cross: its extent along the axis and across it, and how far
/// from it a centre line stays.
struct Wall {
    along: (Nm, Nm),
    across: (Nm, Nm),
    keepout: Nm,
    /// Bit per layer.
    layers: u64,
}

/// How far (`0 .. pitch`, per axis) to move the grid's first corner out of the outline, so
/// that most gaps narrower than `pitch` have a grid line. `keepout(clearance)` is the
/// distance a centre line keeps from copper, `edge` the one from the board edge.
/// No shift at all if none opens more gaps.
pub(crate) fn grid_shift(board: &Board, pitch: Nm, keepout: impl Fn(Nm) -> Nm, edge: Nm) -> Point {
    let signal = (0..board.copper_layer_count().min(64))
        .filter(|&l| !board.is_plane_layer(LayerId(l as u8)))
        .fold(0u64, |m, l| m | 1 << l);
    let axis = |vertical: bool| {
        let pick = |p: Point| if vertical { (p.y, p.x) } else { (p.x, p.y) };
        let wall = |a: Point, b: Point, keepout, layers| {
            let ((a0, a1), (b0, b1)) = (pick(a), pick(b));
            Wall {
                along: (a0.min(b0), a0.max(b0)),
                across: (a1.min(b1), a1.max(b1)),
                keepout,
                layers,
            }
        };
        let mut walls: Vec<Wall> = board
            .pads
            .iter()
            .map(|p| {
                let r = p.shape.bbox(p.at);
                let clearance = p
                    .net
                    .map_or(board.rules.clearance, |n| board.clearance_of(n));
                let layers = p.layers.iter().fold(0, |m, l| m | 1u64 << l.0.min(63));
                wall(r.min, r.max, keepout(clearance), layers & signal)
            })
            .collect();
        let o = board.outline;
        let corners = if board.boundary.len() >= 3 {
            board.boundary.clone()
        } else {
            vec![
                o.min,
                Point::new(o.max.x, o.min.y),
                o.max,
                Point::new(o.min.x, o.max.y),
            ]
        };
        // Only edges that run across the axis make a gap with parallel sides.
        walls.extend((0..corners.len()).filter_map(|i| {
            let w = wall(corners[i], corners[(i + 1) % corners.len()], edge, signal);
            (w.along.1 - w.along.0 <= 1000 && w.across.0 < w.across.1).then_some(w)
        }));
        best_shift(&gaps(walls, pitch), pick(o.min).0, pitch)
    };
    Point::new(axis(false), axis(true))
}

/// Gaps between neighbouring walls that a centre line fits through, if they are narrower
/// than `pitch`: first and last position, and on how many layers.
fn gaps(mut walls: Vec<Wall>, pitch: Nm) -> Vec<(Nm, Nm, u32)> {
    walls.sort_by_key(|w| (w.along, w.across));
    let reach = 2 * walls.iter().map(|w| w.keepout).max().unwrap_or(0) + pitch;
    let mut out = Vec::new();
    for (i, a) in walls.iter().enumerate() {
        let next = walls[i + 1..]
            .iter()
            .take_while(|b| b.along.0 < a.along.1 + reach)
            .find(|b| {
                b.along.0 > a.along.1
                    && b.layers & a.layers != 0
                    && b.across.0 < a.across.1
                    && a.across.0 < b.across.1
            });
        if let Some(b) = next {
            let (first, last) = (a.along.1 + a.keepout, b.along.0 - b.keepout);
            if first <= last && last - first < pitch {
                out.push((first, last, (a.layers & b.layers).count_ones()));
            }
        }
    }
    out
}

/// The shift for which most `gaps` have a line; lines are at
/// `start - shift + pitch / 2 + k * pitch`. In the middle of the best range.
fn best_shift(gaps: &[(Nm, Nm, u32)], start: Nm, pitch: Nm) -> Nm {
    // A gap has a line for the shifts `from ..= from + (last - first)`, modulo `pitch`.
    let ranges: Vec<(Nm, Nm, i64)> = gaps
        .iter()
        .map(|&(first, last, n)| {
            let from = (start + pitch / 2 - last).rem_euclid(pitch);
            (from, last - first, n as i64)
        })
        .collect();
    let open = |shift: Nm| -> i64 {
        let hit = |&&(from, len, _): &&(Nm, Nm, i64)| (shift - from).rem_euclid(pitch) <= len;
        ranges.iter().filter(hit).map(|r| r.2).sum()
    };
    // The number only changes where a range starts or has just ended.
    let mut changes: Vec<Nm> = ranges
        .iter()
        .flat_map(|&(from, len, _)| [from, (from + len + 1) % pitch])
        .collect();
    changes.sort_unstable();
    changes.dedup();
    let mut best = (open(0), 0);
    for (i, &at) in changes.iter().enumerate() {
        let end = match changes.get(i + 1) {
            Some(&next) => next,
            None => changes[0] + pitch,
        };
        let n = open(at);
        if n > best.0 {
            best = (n, (at + (end - 1 - at) / 2) % pitch);
        }
    }
    best.1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_go_through_the_gaps() {
        // Gaps of 20 every 254: with a pitch of 100 no shift gives all of them a line.
        let gaps: Vec<_> = (0..6)
            .map(|i| (1000 + 254 * i, 1020 + 254 * i, 1))
            .collect();
        let hits = |shift: Nm| {
            let line = |p: Nm| (p - (50 - shift)).rem_euclid(100) == 0;
            gaps.iter().filter(|g| (g.0..=g.1).any(line)).count()
        };
        let shift = best_shift(&gaps, 0, 100);
        let most = (0..100).map(hits).max().unwrap();
        assert!((0..100).contains(&shift));
        assert_eq!(hits(shift), most);
        assert!(hits(0) < most);
    }

    #[test]
    fn stays_where_it_is_without_need() {
        assert_eq!(best_shift(&[], 7, 100), 0);
        assert_eq!(best_shift(&[(45, 55, 1), (340, 360, 2)], 0, 100), 0);
    }
}
