//! Quality metrics of the copper on a board, comparable between routers.
//!
//! [`measure`] turns a board plus its [`DrcReport`] into [`Metrics`]; [`compare`] scores
//! them against a reference result (e.g. Freerouting's) and checks thresholds.
//!
//! Like the DRC, this knows nothing about the router: it reads tracks and vias only, so
//! Sigil and Freerouting results are measured the same way.
//!
//! Geometry metrics work on track endpoints. At a point where exactly two tracks of the
//! same net meet on one layer, the joint is either a **bend** (direction changes) or a
//! **split** (straight through: two segments that could be one). Joints with three or more
//! tracks are T-junctions and are not counted.

use std::collections::HashMap;

use crate::{
    board::{Board, LayerId, NetId},
    drc::{DrcReport, Issue, IssueKind},
    geom::Point,
    units::Nm,
};

/// Measured quality of one routing result.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Metrics {
    pub tracks: usize,
    pub vias: usize,
    /// Total track length.
    pub length: Nm,
    /// Length of tracks that are neither horizontal nor vertical (45° and any-angle).
    pub diagonal_length: Nm,
    /// Two-track joints where the direction changes.
    pub bends: usize,
    /// Two-track joints that go straight through (mergeable segments).
    pub splits: usize,
    pub unconnected: usize,
    pub incomplete_nets: usize,
    pub drc_violations: usize,
    pub drc_shorts: usize,
    /// Error-level manufacturing / quality issues (edge, drills, stubs, weak joins).
    #[cfg_attr(feature = "serde", serde(default))]
    pub drc_errors: usize,
    /// Warning-level issues (useless vias, acute angles).
    #[cfg_attr(feature = "serde", serde(default))]
    pub drc_warnings: usize,
    /// Those of the warnings that KiCad calls errors: pads with too few thermal spokes.
    #[cfg_attr(feature = "serde", serde(default))]
    pub starved: usize,
}

impl Metrics {
    /// No DRC violations, nothing unconnected and no error-level issues.
    pub fn is_clean(&self) -> bool {
        self.drc_violations == 0 && self.unconnected == 0 && self.drc_errors == 0
    }
}

/// Measure the copper currently on `board`; `drc` must be `drc::check(board)`.
pub fn measure(board: &Board, drc: &DrcReport) -> Metrics {
    let mut ends: HashMap<(LayerId, NetId, Point), Vec<Point>> = HashMap::new();
    let mut diagonal_length = 0;
    for t in board.tracks.iter().filter(|t| t.start != t.end) {
        if t.start.x != t.end.x && t.start.y != t.end.y {
            diagonal_length += seg_len(t.start, t.end);
        }
        ends.entry((t.layer, t.net, t.start))
            .or_default()
            .push(t.end);
        ends.entry((t.layer, t.net, t.end))
            .or_default()
            .push(t.start);
    }
    let (mut bends, mut splits) = (0, 0);
    for (&(_, _, p), others) in &ends {
        if let [a, b] = others[..] {
            let (u, v) = (vec(p, a), vec(p, b));
            let cross = u.0 * v.1 - u.1 * v.0;
            let dot = u.0 * v.0 + u.1 * v.1;
            if cross == 0 && dot < 0 {
                splits += 1;
            } else {
                bends += 1;
            }
        }
    }
    Metrics {
        tracks: board.tracks.len(),
        vias: board.vias.len(),
        length: board.track_length(),
        diagonal_length,
        bends,
        splits,
        unconnected: drc.unconnected,
        incomplete_nets: drc.incomplete_nets.len(),
        drc_violations: drc.violations.len(),
        drc_shorts: drc.shorts(),
        drc_errors: drc.errors(),
        drc_warnings: drc.warnings(),
        starved: {
            let starved = |i: &&Issue| i.kind == IssueKind::StarvedThermal;
            drc.issues.iter().filter(starved).count()
        },
    }
}

fn seg_len(a: Point, b: Point) -> Nm {
    ((b.x - a.x) as f64).hypot((b.y - a.y) as f64).round() as Nm
}

fn vec(from: Point, to: Point) -> (i128, i128) {
    ((to.x - from.x) as i128, (to.y - from.y) as i128)
}

/// Upper bounds for [`compare`], as ratios to the reference (`1.1` = at most 10% worse).
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Thresholds {
    pub max_vias_ratio: f64,
    pub max_length_ratio: f64,
}

impl Default for Thresholds {
    /// The project target: no worse than ~10% of the Freerouting baseline.
    fn default() -> Self {
        Self {
            max_vias_ratio: 1.1,
            max_length_ratio: 1.1,
        }
    }
}

/// A result scored against a reference.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Comparison {
    /// `vias / reference vias` (`None` if the reference has none).
    pub vias_ratio: Option<f64>,
    pub length_ratio: Option<f64>,
    pub bends_ratio: Option<f64>,
    /// Mean of the via and length ratios; `1.0` = as good as the reference, lower is
    /// better. `None` if the result is not clean (DRC violations or unconnected): an
    /// unclean result has no quality score, it is broken.
    pub score: Option<f64>,
    /// Clean, and every ratio within its threshold.
    pub pass: bool,
    /// Human-readable reasons for `pass == false`.
    pub failures: Vec<String>,
}

/// Score `result` against `reference` (both from [`measure`]).
pub fn compare(result: &Metrics, reference: &Metrics, limits: Thresholds) -> Comparison {
    let ratio = |a: f64, b: f64| (b > 0.0).then_some(a / b);
    let vias_ratio = ratio(result.vias as f64, reference.vias as f64);
    let length_ratio = ratio(result.length as f64, reference.length as f64);
    let bends_ratio = ratio(result.bends as f64, reference.bends as f64);

    let mut failures = Vec::new();
    if result.unconnected > 0 {
        failures.push(format!("{} unconnected", result.unconnected));
    }
    if result.drc_violations > 0 {
        failures.push(format!(
            "{} DRC violations ({} shorts)",
            result.drc_violations, result.drc_shorts
        ));
    }
    for (name, r, max) in [
        ("vias", vias_ratio, limits.max_vias_ratio),
        ("length", length_ratio, limits.max_length_ratio),
    ] {
        if let Some(r) = r.filter(|&r| r > max) {
            failures.push(format!("{name} ratio {r:.3} > {max}"));
        }
    }
    let score = match (result.is_clean(), vias_ratio, length_ratio) {
        (true, Some(v), Some(l)) => Some((v + l) / 2.0),
        (true, None, Some(l)) => Some(l),
        _ => None,
    };
    Comparison {
        vias_ratio,
        length_ratio,
        bends_ratio,
        score,
        pass: failures.is_empty(),
        failures,
    }
}

/// Index of the best of several results of the same board (e.g. restarts with different
/// net orders). A clean result beats any unclean one; unclean ones rank by unconnected
/// connections, then DRC violations; clean ones by starved pads (errors in KiCad), then by
/// [`compare`]'s score against the first
/// clean result (the mean of the via and length ratios — the same trade-off the
/// Freerouting comparison uses), then by bends. `None` for an empty slice.
pub fn best(results: &[Metrics]) -> Option<usize> {
    let base = results.iter().find(|m| m.is_clean());
    let key = |m: &Metrics| match base {
        Some(b) if m.is_clean() => {
            let c = compare(m, b, Thresholds::default());
            (0, m.starved, c.score.unwrap_or(f64::INFINITY), m.bends)
        }
        _ => (1, m.unconnected, m.drc_violations as f64, m.bends),
    };
    (0..results.len()).min_by(|&a, &b| {
        let (ka, kb) = (key(&results[a]), key(&results[b]));
        ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        board::{Net, Track},
        geom::Rect,
        units::mm,
    };

    fn track(a: (i64, i64), b: (i64, i64)) -> Track {
        Track {
            start: Point::new(mm(a.0 as f64), mm(a.1 as f64)),
            end: Point::new(mm(b.0 as f64), mm(b.1 as f64)),
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(1),
        }
    }

    fn board(tracks: Vec<Track>) -> Board {
        let mut b = Board::with_signal_layers(
            Rect::new(Point::new(0, 0), Point::new(mm(50.0), mm(50.0))),
            2,
        );
        b.nets.push(Net::new(NetId(1), "A"));
        b.tracks = tracks;
        b
    }

    #[test]
    fn counts_bends_splits_and_diagonals() {
        // L-shape (1 bend), then a straight split, then a 45° leg (1 bend).
        let b = board(vec![
            track((0, 0), (10, 0)),
            track((10, 0), (10, 10)),
            track((10, 10), (10, 20)),
            track((10, 20), (15, 25)),
        ]);
        let m = measure(&b, &DrcReport::default());
        assert_eq!((m.bends, m.splits), (2, 1));
        assert_eq!(
            m.diagonal_length,
            (mm(5.0) as f64 * 2f64.sqrt()).round() as Nm
        );
    }

    #[test]
    fn t_junction_is_neither_bend_nor_split() {
        let b = board(vec![
            track((0, 0), (10, 0)),
            track((10, 0), (20, 0)),
            track((10, 0), (10, 10)),
        ]);
        let m = measure(&b, &DrcReport::default());
        assert_eq!((m.bends, m.splits), (0, 0));
    }

    #[test]
    fn compare_scores_clean_results_and_flags_regressions() {
        let reference = Metrics {
            vias: 100,
            length: mm(1000.0),
            ..Default::default()
        };
        let good = Metrics {
            vias: 105,
            length: mm(1000.0),
            ..reference.clone()
        };
        let c = compare(&good, &reference, Thresholds::default());
        assert!(c.pass, "{:?}", c.failures);
        assert!((c.score.unwrap() - 1.025).abs() < 1e-9);

        let many_vias = Metrics {
            vias: 200,
            ..good.clone()
        };
        assert!(!compare(&many_vias, &reference, Thresholds::default()).pass);

        let broken = Metrics {
            unconnected: 1,
            ..good
        };
        let c = compare(&broken, &reference, Thresholds::default());
        assert!(!c.pass && c.score.is_none());
    }

    #[test]
    fn best_prefers_clean_then_fewer_vias_and_shorter() {
        let m = |vias, length, unconnected| Metrics {
            vias,
            length: mm(length),
            unconnected,
            ..Default::default()
        };
        let mut results = [
            m(100, 1000.0, 1), // fewest vias, but broken
            m(200, 1000.0, 0),
            m(180, 1050.0, 0), // (0.9 + 1.05) / 2 = 0.975 < 1
            m(190, 990.0, 0),  // (0.95 + 0.99) / 2 = 0.97: best
        ];
        assert_eq!(best(&results), Some(3));
        assert_eq!(best(&results[..1]), Some(0));
        assert_eq!(best(&[]), None);
        // Fewer vias do not make up for a starved pad.
        results[3].starved = 1;
        assert_ne!(best(&results), Some(3));
    }
}
