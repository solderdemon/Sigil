//! Whole-router tests: every mode, judged by the DRC.

use std::sync::Arc;

use sigil_core::{Board, LayerId, Net, NetId, Pad, PadShape, Point, Rect, Track, ViaSize, drc, mm};

use super::{
    RouteOptions, RouteResult, Router,
    congestion::{Congestion, PadBans},
    nets::{install, net_states},
    prepare_grid,
    search::{Search, spanning_tree},
    shove::{Goal, Move, loose_ends},
};
use crate::{CpuSolver, RoutingGrid, parallel::Executor};

fn pad(x: f64, y: f64, net: u32, layer: u8) -> Pad {
    Pad {
        name: None,
        at: Point::new(mm(x), mm(y)),
        shape: PadShape::Rect {
            w: mm(1.0),
            h: mm(1.0),
        },
        layers: vec![LayerId(layer)],
        net: Some(NetId(net)),
        drill: None,
        clearance: None,
    }
}

fn board(layers: u8) -> Board {
    Board::with_signal_layers(
        Rect::new(Point::new(0, 0), Point::new(mm(20.0), mm(20.0))),
        layers,
    )
}

/// Lockstep batches (a batching solver, here the CPU sweep reference) give exactly the
/// routing of the one-net-at-a-time loop with A*, for every batching and window mode.
#[test]
fn lockstep_batches_match_sequential_routing() {
    let mut b = board(2);
    let mut seed = 0x0dd_ba11_u32;
    let mut rnd = move |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    b.nets = (1..=7)
        .map(|n| Net::new(NetId(n), format!("N{n}")))
        .collect();
    for n in 1..=7 {
        for _ in 0..2 + rnd(3) {
            let (x, y) = (1.5 + rnd(17) as f64, 1.5 + rnd(17) as f64);
            if b.pads
                .iter()
                .all(|p| (p.at.x - mm(x)).abs().max((p.at.y - mm(y)).abs()) > mm(1.6))
            {
                b.pads.push(pad(x, y, n, rnd(2) as u8));
            }
        }
    }
    for (batch, overlap, margin, conn, connections, diagonal) in [
        (1, false, None, false, false, false),
        (4, false, None, false, false, false),
        (8, true, None, false, false, false),
        (8, true, Some(8), false, false, false),
        (8, true, Some(8), true, false, false),
        (1, false, None, false, true, false),
        (8, true, None, false, true, false),
        (8, true, Some(8), false, true, false),
        (1, false, None, false, false, true),
        (8, true, Some(8), true, false, true),
        (8, true, Some(8), false, true, true),
    ] {
        let options = RouteOptions {
            batch,
            batch_overlap: overlap,
            window_margin: margin,
            connection_window: conn,
            connections,
            diagonal,
            diagonal_cost: 1.0,
            ..Default::default()
        };
        let want = pollster::block_on(Router::new(CpuSolver::default(), options.clone()).route(&b))
            .unwrap();
        let lockstep = crate::SweepSolver {
            batched: true,
            ..Default::default()
        };
        let got = pollster::block_on(Router::new(lockstep, options).route(&b)).unwrap();
        let what = format!(
            "batch {batch}, overlap {overlap}, margin {margin:?}, conn {conn}, \
             connections {connections}, diagonal {diagonal}"
        );
        assert!(!want.routed.is_empty(), "{what}");
        assert_eq!(got.tracks, want.tracks, "{what}");
        assert_eq!(got.vias, want.vias, "{what}");
        assert_eq!(got.failed, want.failed, "{what}");
        assert_eq!(got.iterations, want.iterations, "{what}");
    }
}

/// Scoped threads, as the CLI runs them.
struct Threads(usize);

impl Executor for Threads {
    fn threads(&self) -> usize {
        self.0
    }

    fn run<'a>(&self, tasks: Vec<Box<dyn FnOnce() + Send + 'a>>) {
        std::thread::scope(|s| {
            for t in tasks {
                s.spawn(t);
            }
        });
    }
}

/// Parallel batches (ADR-0006) give exactly the one-thread batch routing, for any
/// number of workers and every search mode the CPU solver has, via clean-up
/// included (grouped, so independent of the thread count), and stay DRC-clean.
#[test]
fn parallel_batches_match_sequential_batches() {
    let mut b = board(2);
    let mut seed = 0x5eed_1234_u32;
    let mut rnd = move |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    b.nets = (1..=14)
        .map(|n| Net::new(NetId(n), format!("N{n}")))
        .collect();
    for n in 1..=14 {
        for _ in 0..2 + rnd(3) {
            let (x, y) = (1.5 + rnd(17) as f64, 1.5 + rnd(17) as f64);
            if b.pads
                .iter()
                .all(|p| (p.at.x - mm(x)).abs().max((p.at.y - mm(y)).abs()) > mm(1.6))
            {
                b.pads.push(pad(x, y, n, rnd(2) as u8));
            }
        }
    }
    for (batch, overlap, margin, connections, diagonal, bend_cost) in [
        (8, true, None, false, false, 0.0),
        (4, false, None, false, false, 0.0),
        (8, true, Some(6), false, false, 0.0),
        (8, true, None, true, false, 0.0),
        (8, true, None, false, true, 0.0),
        (8, true, None, false, false, 1.0),
    ] {
        let options = RouteOptions {
            batch,
            batch_overlap: overlap,
            window_margin: margin,
            connections,
            diagonal,
            diagonal_cost: 1.0,
            bend_cost,
            ..Default::default()
        };
        let want = pollster::block_on(Router::new(CpuSolver::default(), options.clone()).route(&b))
            .unwrap();
        assert!(!want.routed.is_empty());
        assert_drc_clean(&b, &want);
        let executors: [Arc<dyn Executor>; 3] = [
            Arc::new(crate::parallel::Sequential(2)),
            Arc::new(crate::parallel::Sequential(5)),
            Arc::new(Threads(4)),
        ];
        for exec in executors {
            let n = exec.threads();
            let got = pollster::block_on(
                Router::new(CpuSolver::default(), options.clone())
                    .with_executor(exec)
                    .route(&b),
            )
            .unwrap();
            let what = format!(
                "{n} workers, batch {batch}, overlap {overlap}, margin {margin:?}, \
                 connections {connections}, diagonal {diagonal}, bend {bend_cost}"
            );
            assert!(got.parallel_nets > 0, "{what}");
            assert_eq!(got.tracks, want.tracks, "{what}");
            assert_eq!(got.vias, want.vias, "{what}");
            assert_eq!(got.failed, want.failed, "{what}");
            assert_eq!(got.iterations, want.iterations, "{what}");
        }
    }
}

#[test]
fn spanning_tree_links_nearest_terminals() {
    let grid = RoutingGrid::from_board(&board(1), mm(0.5)).unwrap();
    let at = |x, y| vec![grid.idx(x, y, 0)];
    // A row 0-10-30 and a terminal above the middle one.
    let t = [at(0, 0), at(30, 0), at(10, 0), at(10, 5)];
    assert_eq!(spanning_tree(&grid, &t), vec![(0, 2), (2, 3), (2, 1)]);
    assert_eq!(spanning_tree(&grid, &t[..1]), vec![]);
}

/// Connection routing: a multi-pin net still comes out connected and DRC-clean.
#[test]
fn connection_routing_connects_every_pin() {
    let mut b = board(2);
    b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
    b.pads = vec![
        pad(2.0, 2.0, 1, 0),
        pad(18.0, 2.0, 1, 0),
        pad(10.0, 18.0, 1, 1),
        pad(2.0, 18.0, 1, 0),
        pad(2.0, 10.0, 2, 0),
        pad(18.0, 10.0, 2, 0),
    ];
    let options = RouteOptions {
        connections: true,
        ..Default::default()
    };
    let res = pollster::block_on(Router::new(CpuSolver::default(), options).route(&b)).unwrap();
    assert_eq!(res.failed, vec![]);
    assert_drc_clean(&b, &res);
}

#[test]
fn routes_two_nets_on_two_layers() {
    let mut b = board(2);
    b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
    b.pads = vec![
        pad(2.0, 10.0, 1, 0),
        pad(18.0, 10.0, 1, 0),
        pad(10.0, 2.0, 2, 0),
        pad(10.0, 18.0, 2, 1),
    ];

    let mut router = Router::new(CpuSolver::default(), RouteOptions::default());
    let res = pollster::block_on(router.route(&b)).unwrap();
    assert_eq!(res.failed, vec![]);
    assert_eq!(res.routed.len(), 2);
    assert!(!res.tracks.is_empty());
    assert!(!res.vias.is_empty(), "net B must change layers");
    assert_drc_clean(&b, &res);
}

fn assert_drc_clean(board: &Board, res: &RouteResult) {
    let mut b = board.clone();
    res.apply(&mut b);
    let r = drc::check(&b);
    assert!(r.is_clean(), "{r:#?}");
}

fn route(b: &Board, options: RouteOptions) -> RouteResult {
    pollster::block_on(Router::new(CpuSolver::default(), options).route(b)).unwrap()
}

fn track(a: (f64, f64), b: (f64, f64), layer: u8, net: u32) -> Track {
    Track {
        start: Point::new(mm(a.0), mm(a.1)),
        end: Point::new(mm(b.0), mm(b.1)),
        width: mm(0.2),
        layer: LayerId(layer),
        net: NetId(net),
    }
}

fn keepout(x: (f64, f64), y: (f64, f64), layers: Vec<LayerId>) -> sigil_core::Keepout {
    let p = |x, y| Point::new(mm(x), mm(y));
    sigil_core::Keepout {
        outline: vec![p(x.0, y.0), p(x.1, y.0), p(x.1, y.1), p(x.0, y.1)],
        holes: vec![],
        grow: 0,
        layers,
        tracks: true,
        vias: true,
        cutout: false,
        hole: None,
    }
}

/// A keep-out across the straight line of a default and a wide net: both go around, or
/// under it where it is on one layer; the DRC sees it when they do not.
#[test]
fn routes_stay_out_of_keepouts() {
    let mut b = board(2);
    let mut wide = Net::new(NetId(1), "PWR");
    wide.track_width = Some(mm(0.6));
    b.nets = vec![wide, Net::new(NetId(2), "SIG")];
    b.pads = vec![
        pad(2.0, 9.0, 1, 0),
        pad(18.0, 9.0, 1, 0),
        pad(2.0, 11.0, 2, 0),
        pad(18.0, 11.0, 2, 0),
    ];
    let free = route(&b, RouteOptions::default());
    for layers in [vec![], vec![LayerId(0)]] {
        let one_layer = !layers.is_empty();
        let mut k = b.clone();
        // All but a gap at the bottom; on one layer, the full height of the board.
        let top = if one_layer { 20.0 } else { 16.0 };
        k.keepouts = vec![keepout((9.0, 11.0), (0.0, top), layers)];
        let res = route(&k, RouteOptions::default());
        assert_eq!(res.failed, vec![]);
        assert_drc_clean(&k, &res);
        assert_eq!(!res.vias.is_empty(), one_layer);

        free.apply(&mut k);
        let r = drc::check(&k);
        assert!(r.issues.iter().any(|i| i.kind == drc::IssueKind::Keepout));
        assert!(!r.is_clean());
    }
}

/// Areas closed only to vias or only to tracks let the other through.
#[test]
fn via_and_track_keepouts_are_separate() {
    let mut b = board(2);
    b.nets = vec![Net::new(NetId(1), "A")];
    b.pads = vec![pad(5.0, 10.0, 1, 0), pad(15.0, 10.0, 1, 1)];
    let mut k = keepout((0.0, 12.0), (0.0, 20.0), vec![LayerId(1)]);
    k.tracks = false;
    b.keepouts = vec![k];
    let res = route(&b, RouteOptions::default());
    assert_drc_clean(&b, &res);
    assert!(
        res.vias.iter().all(|v| v.at.x >= mm(12.5)),
        "{:?}",
        res.vias
    );

    (b.keepouts[0].tracks, b.keepouts[0].vias) = (true, false);
    b.keepouts[0].layers = vec![LayerId(0)];
    b.keepouts[0].outline = keepout((8.0, 20.0), (0.0, 20.0), vec![]).outline;
    let res = route(&b, RouteOptions::default());
    assert_drc_clean(&b, &res);
}

/// Copper from before routing: other nets go around it (by layer change here), its own
/// net is completed from it and nothing is routed twice.
#[test]
fn existing_copper_is_kept_and_used() {
    let mut b = board(2);
    b.nets = (1..=3)
        .map(|n| Net::new(NetId(n), format!("N{n}")))
        .collect();
    b.pads = vec![
        // Fully routed already: a wall across the board.
        pad(10.0, 1.0, 1, 0),
        pad(10.0, 19.0, 1, 0),
        // Has to cross it.
        pad(3.0, 5.0, 2, 0),
        pad(17.0, 5.0, 2, 0),
        // Two of three pads joined, off the grid.
        pad(3.0, 12.0, 3, 0),
        pad(8.0, 12.0, 3, 0),
        pad(5.5, 17.0, 3, 0),
    ];
    b.tracks = vec![
        track((10.0, 1.0), (10.0, 19.0), 0, 1),
        track((3.0, 12.0), (5.0, 14.03), 0, 3),
        track((5.0, 14.03), (8.0, 12.0), 0, 3),
    ];
    for diagonal in [false, true] {
        let res = route(
            &b,
            RouteOptions {
                diagonal,
                ..Default::default()
            },
        );
        assert_eq!(res.routed, vec![NetId(3), NetId(2)]);
        assert_drc_clean(&b, &res);
        // From the existing corner, not from a pad: shorter than pad to pad (≥ 5.6 mm).
        let len: Vec<Track> = (res.tracks.iter())
            .filter(|t| t.net == NetId(3))
            .cloned()
            .collect();
        assert!(sigil_core::board::tracks_length(&len) < mm(4.0));
    }
    // Its own result is complete: routing again adds nothing.
    route(&b, RouteOptions::default()).apply(&mut b);
    let again = route(&b, RouteOptions::default());
    assert!(again.tracks.is_empty() && again.vias.is_empty() && again.failed.is_empty());
}

/// Rip out random pieces of a routed board and route again: still clean. Also with the
/// batching solver.
#[test]
fn partly_routed_boards_come_out_clean() {
    let mut seed = 0x00c0_99e2_u32;
    let mut rnd = move |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    for _ in 0..6 {
        let mut b = board(2);
        b.nets = (1..=8)
            .map(|n| Net::new(NetId(n), format!("N{n}")))
            .collect();
        b.nets[0].track_width = Some(mm(0.4));
        for n in 1..=8 {
            for _ in 0..3 {
                let (x, y) = (1.5 + rnd(17) as f64, 1.5 + rnd(17) as f64);
                let far = |p: &Pad| (p.at.x - mm(x)).abs().max((p.at.y - mm(y)).abs()) > mm(1.6);
                if b.pads.iter().all(far) {
                    b.pads.push(pad(x, y, n, rnd(2) as u8));
                }
            }
        }
        route(&b, RouteOptions::default()).apply(&mut b);
        assert!(drc::check(&b).is_clean());
        // Whole nets, so that no loose ends stay behind.
        let gone = [NetId(1 + rnd(8)), NetId(1 + rnd(8)), NetId(1)];
        b.tracks.retain(|t| !gone.contains(&t.net));
        b.vias.retain(|v| !gone.contains(&v.net));
        let res = route(&b, RouteOptions::default());
        assert_eq!(res.failed, vec![]);
        assert_drc_clean(&b, &res);
        let sweep = crate::SweepSolver {
            batched: true,
            ..Default::default()
        };
        let swept =
            pollster::block_on(Router::new(sweep, RouteOptions::default()).route(&b)).unwrap();
        assert_eq!((swept.tracks, swept.vias), (res.tracks, res.vias));
    }
}

/// The grid's pad rings are sized for default-width tracks and say nothing about vias.
/// A wide net squeezed past round pads of another net, and a net that has to drop a
/// via between pads, must still come out clean under the real-geometry DRC.
#[test]
fn wide_tracks_and_vias_keep_clear_of_pads() {
    let mut b = board(2);
    let mut wide = Net::new(NetId(1), "PWR");
    wide.track_width = Some(mm(0.6));
    b.nets = vec![wide, Net::new(NetId(2), "SIG"), Net::new(NetId(3), "X")];
    let round = |x: f64, y: f64, net: u32, layers: Vec<LayerId>| Pad {
        name: None,
        at: Point::new(mm(x), mm(y)),
        shape: PadShape::Circle { d: mm(1.6) },
        layers,
        net: Some(NetId(net)),
        drill: None,
        clearance: None,
    };
    let both = || vec![LayerId(0), LayerId(1)];
    b.pads = vec![
        pad(2.0, 10.0, 1, 0),
        pad(18.0, 10.0, 1, 0),
        // A row of through-hole pads of net X across the wide net's straight line,
        // with gaps a 0.6 mm track fits through only with exact keep-outs.
        round(10.0, 6.0, 3, both()),
        round(10.0, 8.54, 3, both()),
        round(10.0, 11.08, 3, both()),
        round(10.0, 13.62, 3, both()),
        // SIG: from a top-layer pad to a bottom-layer pad on the other side of the row.
        pad(8.0, 2.0, 2, 0),
        pad(12.0, 2.0, 2, 1),
    ];
    // Also with 45° steps: diagonals must not cut past the pads' keep-outs.
    for (diagonal, diagonal_cost) in [(false, 0.0), (true, 0.0), (true, 1.0)] {
        let options = RouteOptions {
            diagonal,
            diagonal_cost,
            ..Default::default()
        };
        let res = pollster::block_on(Router::new(CpuSolver::default(), options).route(&b)).unwrap();
        assert_eq!(
            res.failed,
            vec![],
            "diagonal {diagonal}, iterations: {}",
            res.iterations
        );
        assert_drc_clean(&b, &res);
    }
}

/// Between two nets the larger clearance counts, whoever is routed: a net that asks for
/// more than its neighbours keeps it from their pads, from copper that was there before and
/// from their tracks, also from wide ones; a class below the default changes nothing.
#[test]
fn the_larger_clearance_of_two_nets_is_kept() {
    let mut b = board(2);
    let net = |id, width: Option<f64>, clearance: Option<f64>| {
        let mut n = Net::new(NetId(id), format!("N{id}"));
        n.track_width = width.map(mm);
        n.clearance = clearance.map(mm);
        n
    };
    b.nets = vec![
        net(1, None, Some(0.7)),
        net(2, Some(0.8), None),
        net(3, None, None),
        net(4, None, Some(0.1)),
        net(5, Some(0.5), Some(0.4)),
    ];
    // Crossing pairs of pads on both sides, and rows of other nets' pads in between whose
    // gaps are passable only for the nets that ask for little.
    for n in 1..=5u32 {
        let y = 2.0 + 3.0 * n as f64;
        b.pads.push(pad(2.0, y, n, 0));
        b.pads.push(pad(18.0, 20.0 - y, n, (n % 2) as u8));
        b.pads.push(pad(8.0, 1.0 + 1.9 * n as f64, 6 - n, 0));
        b.pads.push(pad(11.0, 9.0 + 1.9 * n as f64, n, 1));
    }
    let mut partly = b.clone();
    partly.tracks = vec![track((2.0, 14.0), (5.0, 14.0), 0, 4)];
    partly.pads.push(pad(5.0, 14.0, 4, 0));
    for b in [b, partly] {
        for (batch, connections, window_margin) in
            [(1, false, None), (16, false, None), (16, true, Some(10))]
        {
            let options = RouteOptions {
                batch,
                batch_overlap: batch > 1,
                connections,
                window_margin,
                ..Default::default()
            };
            let what = format!("batch {batch}, connections {connections}");
            let res = route(&b, options.clone());
            assert_eq!(res.failed, vec![], "{what}");
            assert_drc_clean(&b, &res);
            let lockstep = crate::SweepSolver {
                batched: true,
                ..Default::default()
            };
            let sweep = pollster::block_on(Router::new(lockstep, options).route(&b)).unwrap();
            assert_eq!(res.tracks, sweep.tracks, "{what}");
        }
    }
}

/// Every net gets the via of its class, bigger or smaller than the board's, and keeps its
/// distance with it from pads, keep-outs, the edge and the other nets' tracks and vias.
#[test]
fn nets_have_vias_of_their_own_size() {
    let mut b = board(2);
    let size = |diameter, drill| ViaSize {
        diameter: mm(diameter),
        drill: mm(drill),
    };
    let net = |id, width: Option<f64>, via| {
        let mut n = Net::new(NetId(id), format!("N{id}"));
        n.track_width = width.map(mm);
        n.via = via;
        n
    };
    b.nets = vec![
        net(1, None, Some(size(1.2, 0.6))),
        net(2, Some(0.5), None),
        net(3, None, None),
        net(4, None, Some(size(0.45, 0.2))),
        net(5, Some(0.4), Some(size(0.9, 0.4))),
    ];
    b.keepouts = vec![keepout((14.0, 15.0), (9.0, 11.0), vec![LayerId(0)])];
    // Every net changes layers, all within the same few rows.
    for n in 1..=5u32 {
        let y = 5.0 + 1.6 * n as f64;
        b.pads.push(pad(2.0, y, n, 0));
        b.pads.push(pad(18.0, 20.0 - y, n, 1));
        b.pads.push(pad(10.0, 1.0 + 1.9 * n as f64, 6 - n, 0));
    }
    for (batch, connections) in [(1, false), (16, false), (16, true)] {
        for seed in 0..4 {
            let options = RouteOptions {
                batch,
                batch_overlap: batch > 1,
                connections,
                seed,
                ..Default::default()
            };
            let what = format!("batch {batch}, connections {connections}, seed {seed}");
            let res = route(&b, options);
            assert_eq!(res.failed, vec![], "{what}");
            assert_drc_clean(&b, &res);
            for n in &b.nets {
                let mut vias = res.vias.iter().filter(|v| v.net == n.id).peekable();
                assert!(vias.peek().is_some(), "{what}: net {:?}", n.id);
                let of = b.via_of(n.id);
                assert!(vias.all(|v| (v.diameter, v.drill) == (of.diameter, of.drill)));
            }
        }
    }
}

/// For every two nets one of the footprints has room for all that the rules ask for.
#[test]
fn one_of_two_footprints_keeps_every_distance() {
    let mut b = board(2);
    for (w, c, v) in (0..27).map(|k| (k % 3, k / 3 % 3, k / 9)) {
        let mut n = Net::new(NetId(b.nets.len() as u32 + 1), "N");
        n.track_width = [None, Some(mm(0.1)), Some(mm(0.5))][w];
        n.clearance = [None, Some(mm(0.1)), Some(mm(0.4))][c];
        n.via = [(0.6, 0.3), (0.4, 0.2), (1.0, 0.5)].map(|(diameter, drill)| {
            Some(ViaSize {
                diameter: mm(diameter),
                drill: mm(drill),
            })
        })[v];
        b.nets.push(n);
    }
    let room = |n: &Net| (n.id, super::nets::Spacing::new(&b, n.id));
    let nets: Vec<_> = b.nets.iter().map(room).collect();
    for &(i, a) in &nets {
        for &(j, o) in &nets {
            let clr = b.clearance_of(i).max(b.clearance_of(j));
            let (w, v) = (b.track_width_of(i) / 2, b.via_of(i).diameter / 2);
            let (ow, ov) = (b.track_width_of(j) / 2, b.via_of(j).diameter / 2);
            assert!(a.track_track.max(o.track_track) >= w + clr + ow);
            assert!(a.via_track.max(o.track_via) >= v + clr + ow);
            assert!(a.via_via.max(o.via_via) >= v + clr + ov);
        }
    }
}

/// Tracks and vias keep a larger `edge_clearance`, too.
#[test]
fn edge_clearance_is_a_rule_of_the_board() {
    let mut b = board(2);
    b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
    b.nets[1].track_width = Some(mm(0.6));
    // Along the edge; B has to cross A.
    b.pads = vec![
        pad(2.0, 2.0, 1, 0),
        pad(18.0, 2.0, 1, 0),
        pad(10.0, 2.0, 2, 0),
        pad(10.0, 18.0, 2, 1),
    ];
    for clearance in [0.0, 0.3, 0.5, 1.2] {
        b.rules.edge_clearance = mm(clearance);
        let res = route(&b, RouteOptions::default());
        assert_eq!(res.failed, vec![], "{clearance}");
        assert_drc_clean(&b, &res);
    }
}

/// Copper keeps the edge clearance from a cut-out, tracks of every width and vias; from a
/// plain keep-out of the same shape only the track clearance.
#[test]
fn cutouts_have_the_clearance_of_the_edge() {
    let mut b = board(2);
    b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
    b.nets[1].track_width = Some(mm(0.6));
    b.pads = vec![
        pad(2.0, 9.0, 1, 0),
        pad(18.0, 9.0, 1, 0),
        pad(2.0, 11.0, 2, 0),
        pad(18.0, 11.0, 2, 1),
    ];
    // In the way of both, they go around it.
    let hole = keepout((8.0, 12.0), (7.0, 13.0), vec![]);
    let nearest = |b: &Board| {
        let res = route(b, RouteOptions::default());
        assert_eq!(res.failed, vec![]);
        assert_drc_clean(b, &res);
        let gap = |t: &Track| hole.distance(t.start, t.end) - t.width as f64 / 2.0;
        res.tracks.iter().map(gap).fold(f64::INFINITY, f64::min)
    };
    b.rules.edge_clearance = mm(0.8);
    b.keepouts = vec![hole.clone()];
    assert!(nearest(&b) < mm(0.8) as f64);
    b.keepouts[0].cutout = true;
    assert!(nearest(&b) >= mm(0.8) as f64 - 2.0);
}

/// 45° routing on a crowded random board: every net routed, real-geometry DRC clean,
/// and some copper actually diagonal.
#[test]
fn diagonal_routing_is_drc_clean() {
    let mut b = board(2);
    let mut seed = 0x0d1a_60a1_u32;
    let mut rnd = move |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    b.nets = (1..=10)
        .map(|n| Net::new(NetId(n), format!("N{n}")))
        .collect();
    for n in 1..=10 {
        for _ in 0..2 + rnd(2) {
            let (x, y) = (1.5 + rnd(17) as f64, 1.5 + rnd(17) as f64);
            if b.pads
                .iter()
                .all(|p| (p.at.x - mm(x)).abs().max((p.at.y - mm(y)).abs()) > mm(1.6))
            {
                b.pads.push(pad(x, y, n, rnd(2) as u8));
            }
        }
    }
    let options = RouteOptions {
        diagonal: true,
        ..Default::default()
    };
    let res = pollster::block_on(Router::new(CpuSolver::default(), options).route(&b)).unwrap();
    assert_eq!(res.failed, vec![], "iterations: {}", res.iterations);
    assert!(
        res.tracks
            .iter()
            .any(|t| t.start.x != t.end.x && t.start.y != t.end.y),
        "no diagonal track"
    );
    assert_drc_clean(&b, &res);
}

/// Bend cost (ADR-0004), with and without 45° steps: routes everything DRC-clean;
/// the sweep solver refuses it. (Fewer bends: `cpu::tests`; on a board this small
/// the plain search's straight-first backtrace is already near the minimum.)
#[test]
fn bend_cost_routing_is_drc_clean() {
    let mut b = board(2);
    let mut seed = 0x0bed_c057_u32;
    let mut rnd = move |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    b.nets = (1..=10)
        .map(|n| Net::new(NetId(n), format!("N{n}")))
        .collect();
    for n in 1..=10 {
        for _ in 0..2 + rnd(2) {
            let (x, y) = (1.5 + rnd(17) as f64, 1.5 + rnd(17) as f64);
            if b.pads
                .iter()
                .all(|p| (p.at.x - mm(x)).abs().max((p.at.y - mm(y)).abs()) > mm(1.6))
            {
                b.pads.push(pad(x, y, n, rnd(2) as u8));
            }
        }
    }
    for diagonal in [false, true] {
        let options = RouteOptions {
            diagonal,
            bend_cost: 2.0,
            ..Default::default()
        };
        let res = pollster::block_on(Router::new(CpuSolver::default(), options).route(&b)).unwrap();
        assert_eq!(res.failed, vec![], "diagonal {diagonal}");
        assert_drc_clean(&b, &res);
    }
    let options = RouteOptions {
        bend_cost: 1.0,
        ..Default::default()
    };
    let sweep = crate::SweepSolver::default();
    assert!(pollster::block_on(Router::new(sweep, options).route(&b)).is_err());
}

/// Single layer, two nets whose straight lines cross, but there is room to detour:
/// negotiation must push one around the other instead of failing.
#[test]
fn negotiation_resolves_a_crossing_with_a_detour() {
    let mut b = board(1);
    b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
    // A: left→right through the middle. B: from just above the middle to the bottom-right,
    // so B's shortest path would cut through A.
    b.pads = vec![
        pad(2.0, 10.0, 1, 0),
        pad(18.0, 10.0, 1, 0),
        pad(6.0, 6.0, 2, 0),
        pad(6.0, 14.0, 2, 0),
    ];
    // B can go around A's left pad; both nets must end up routed and conflict-free:
    // sequentially, in batches (ADR-0002), and on the sweep solver.
    let run = |batch, sweep: bool, window_margin, connection_window| {
        let options = RouteOptions {
            batch,
            window_margin,
            connection_window,
            // `connection_window` doubles as "route by connections" here: both are
            // per-connection windows, and the detour must work in either mode.
            connections: connection_window,
            ..Default::default()
        };
        if sweep {
            pollster::block_on(Router::new(crate::SweepSolver::default(), options).route(&b))
        } else {
            pollster::block_on(Router::new(CpuSolver::default(), options).route(&b))
        }
        .unwrap()
    };
    let reference = run(1, false, None, false);
    // The detour leaves a 10-cell window: it must grow while B stays in conflict.
    for (batch, sweep, window, conn) in [
        (1, false, None, false),
        (2, false, None, false),
        (2, true, None, false),
        (1, false, Some(10), false),
        (2, true, Some(10), false),
        (1, false, Some(10), true),
        (2, true, Some(10), true),
    ] {
        let res = run(batch, sweep, window, conn);
        assert_eq!(
            res.failed,
            vec![],
            "batch {batch}, sweep {sweep}, window {window:?} ({conn}), iterations: {}",
            res.iterations
        );
        assert_eq!(res.routed.len(), 2);
        assert_drc_clean(&b, &res);
        // Exact full-field sweeps reproduce the reference routing.
        if sweep && window.is_none() {
            assert_eq!(res.tracks, reference.tracks);
        }
    }
}

/// Two rows of 0.5 mm pitch pins (0.35 mm wide, TQFP style), wherever they fall on the
/// 0.2 mm grid: the legal strip between a pin's neighbours is 0.05 mm, so most pins can
/// only be left through an escape (ADR-0009). Every net is routed, clear on the real
/// shapes, and the same in lockstep. Not with 45° steps: their wider footprints do not fit
/// between such pins.
#[test]
fn fine_pitch_pins_are_reached_off_the_grid() {
    for shift in [0.0, 0.07, 0.16] {
        let mut b = board(2);
        b.nets = (1..=8)
            .map(|n| Net::new(NetId(n), format!("N{n}")))
            .collect();
        for n in 1..=8 {
            let x = 7.0 + shift + 0.5 * n as f64;
            for y in [5.0 + shift, 15.0 + shift] {
                let mut p = pad(x, y, n, 0);
                p.shape = PadShape::Rect {
                    w: mm(0.35),
                    h: mm(1.5),
                };
                b.pads.push(p);
            }
        }
        for (batch, connections) in [(1, false), (16, false), (16, true)] {
            let options = RouteOptions {
                batch,
                batch_overlap: batch > 1,
                connections,
                ..Default::default()
            };
            let what = format!("shift {shift}, batch {batch}, connections {connections}");
            let res =
                pollster::block_on(Router::new(CpuSolver::default(), options.clone()).route(&b))
                    .unwrap();
            assert_eq!(res.failed, vec![], "{what}");
            let lockstep = crate::SweepSolver {
                batched: true,
                ..Default::default()
            };
            let sweep = pollster::block_on(Router::new(lockstep, options).route(&b)).unwrap();
            assert_eq!(res.tracks, sweep.tracks, "{what}");
            let mut routed = b.clone();
            routed.tracks = res.tracks;
            routed.vias = res.vias;
            let report = drc::check(&routed);
            assert!(report.is_clean(), "{what}: {report:?}");
        }
    }
}

fn plane(net: u32, layer: u8) -> sigil_core::Plane {
    sigil_core::Plane {
        net: NetId(net),
        layer: LayerId(layer),
        outline: keepout((0.0, 20.0), (0.0, 20.0), vec![]).outline,
        holes: vec![],
    }
}

/// Four layers, GND and VCC inside, SMD pads of both on top and bottom, signals between.
fn board_with_planes() -> Board {
    let mut b = board(4);
    b.nets = ["GND", "VCC", "A", "B", "C"]
        .iter()
        .enumerate()
        .map(|(i, n)| Net::new(NetId(i as u32 + 1), *n))
        .collect();
    for (layer, net) in [(1, 1), (2, 2)] {
        b.layers[layer as usize].kind = sigil_core::LayerKind::Plane;
        b.planes.push(plane(net, layer));
    }
    for (k, x) in [3.0, 7.0, 11.0, 16.0].into_iter().enumerate() {
        let side = if k % 2 == 0 { 0 } else { 3 };
        b.pads.push(pad(x, 4.0, 1, side));
        b.pads.push(pad(x, 15.0, 2, side));
        if k < 3 {
            b.pads.push(pad(x, 8.0, 3 + k as u32, 0));
            b.pads.push(pad(17.0 - x, 12.0, 3 + k as u32, 3));
        }
    }
    b
}

/// Every pad gets its own short way into its plane, no track is on a plane layer, and the
/// vias are beside the SMD pads.
#[test]
fn pads_connect_to_their_plane() {
    let b = board_with_planes();
    let res = route(&b, RouteOptions::default());
    assert_eq!(res.failed, vec![]);
    assert_drc_clean(&b, &res);
    assert!(res.tracks.iter().all(|t| !b.is_plane_layer(t.layer)));
    for net in [1, 2] {
        let net = NetId(net);
        assert_eq!(res.vias.iter().filter(|v| v.net == net).count(), 4);
        let tracks: Vec<Track> = (res.tracks.iter().filter(|t| t.net == net))
            .cloned()
            .collect();
        let length = sigil_core::board::tracks_length(&tracks);
        assert!(length < mm(8.0), "{net:?}: {length}");
    }
    for v in &res.vias {
        let gap = |p: &Pad| p.shape.distance(p.at, v.at);
        assert!(b.pads.iter().all(|p| gap(p) >= mm(0.3) as f64), "{v:?}");
    }

    // The same copper without the planes is open.
    let mut bare = b.clone();
    bare.planes.clear();
    res.apply(&mut bare);
    assert_eq!(drc::check(&bare).unconnected, 6);
}

/// Zones that fill inner *signal* layers connect their nets in the same way, and no track
/// goes there without need.
#[test]
fn full_zones_on_signal_layers_are_planes() {
    let mut b = board_with_planes();
    for l in &mut b.layers {
        l.kind = sigil_core::LayerKind::Signal;
    }
    let on_zones = |res: &RouteResult| {
        let inner = |t: &&Track| [1, 2].contains(&t.layer.0);
        res.tracks.iter().filter(inner).count()
    };
    let vias = |res: &RouteResult| res.vias.iter().filter(|v| v.net.0 <= 2).count();
    let res = route(&b, RouteOptions::default());
    assert_eq!(res.failed, vec![]);
    assert_drc_clean(&b, &res);
    assert_eq!((on_zones(&res), vias(&res)), (0, 8));
}

/// A track may cross a zone when there is no other way, which a plane layer does not allow.
#[test]
fn tracks_cross_full_zones_where_they_must() {
    let mut b = board_with_planes();
    let through = |x, y, net| Pad {
        layers: (0..4).map(LayerId).collect(),
        ..pad(x, y, net, 0)
    };
    b.pads = vec![
        through(3.0, 10.0, 3),
        through(17.0, 10.0, 3),
        through(3.0, 4.0, 1),
        through(17.0, 4.0, 1),
    ];
    // A wall on both outer layers.
    let mut wall = keepout((9.0, 11.0), (-1.0, 21.0), vec![]);
    wall.layers = vec![LayerId(0), LayerId(3)];
    b.keepouts = vec![wall];
    let options = RouteOptions::default();
    assert_eq!(route(&b, options.clone()).failed, [NetId(3)]);
    for l in &mut b.layers {
        l.kind = sigil_core::LayerKind::Signal;
    }
    let res = route(&b, options);
    assert_eq!(res.failed, vec![]);
    assert_drc_clean(&b, &res);
}

/// When a complete route is made again with cheap tracks in the zones (ADR-0017).
#[test]
fn zones_cut_up_for_nothing() {
    let track = |x: f64, layer| Track {
        start: Point::new(0, 0),
        end: Point::new(mm(x), 0),
        width: mm(0.2),
        layer: LayerId(layer),
        net: NetId(1),
    };
    let zones = [LayerId(1), LayerId(2)];
    let tracks = [track(5.0, 0), track(2.0, 1), track(1.0, 2), track(2.0, 3)];
    assert_eq!(super::share_on(&tracks, &zones), 0.3);
    assert_eq!(super::share_on(&[], &zones), 0.0);

    assert!(super::cut_up_for_nothing([0, 0, 24], 0.3));
    assert!(
        !super::cut_up_for_nothing([0, 0, 24], 0.04),
        "zones are whole"
    );
    assert!(
        !super::cut_up_for_nothing([0, 0, 0], 0.5),
        "nothing to repair"
    );
}

/// A net that its zone joins completely is repaired with tracks when another net cuts the
/// zone.
#[test]
fn a_cut_zone_is_repaired() {
    let mut b = board_with_planes();
    for l in &mut b.layers {
        l.kind = sigil_core::LayerKind::Signal;
    }
    let through = |x, y, net| Pad {
        layers: (0..4).map(LayerId).collect(),
        ..pad(x, y, net, 0)
    };
    b.pads = vec![
        through(3.0, 4.0, 1),
        through(17.0, 4.0, 1),
        through(10.0, 4.0, 3),
        through(10.0, 16.0, 3),
    ];
    // Only a neck joins the two halves of the zone, and net 3 has to cross it: a wall is on
    // every other layer.
    b.planes[0].holes = vec![
        keepout((9.0, 11.0), (-1.0, 8.0), vec![]).outline,
        keepout((9.0, 11.0), (12.0, 21.0), vec![]).outline,
    ];
    let mut wall = keepout((-1.0, 21.0), (9.0, 11.0), vec![]);
    wall.layers = vec![LayerId(0), LayerId(2), LayerId(3)];
    let side = |x| keepout(x, (9.0, 11.0), vec![LayerId(1)]);
    b.keepouts = vec![wall, side((7.0, 9.0)), side((11.0, 13.0))];
    let mut router = Router::new(CpuSolver::default(), RouteOptions::default());
    let res = pollster::block_on(router.route_once(&b)).unwrap();
    assert_drc_clean(&b, &res);
    assert!(res.tracks.iter().any(|t| t.net == NetId(1)));
}

/// No via so close to a through-hole pad that its drill could meet the hole, also when the
/// net needs one near by.
#[test]
fn vias_keep_off_the_holes_of_their_own_pads() {
    let mut b = board(2);
    b.nets = vec![Net::new(NetId(1), "A")];
    let through = Pad {
        layers: vec![LayerId(0), LayerId(1)],
        ..pad(10.0, 10.0, 1, 0)
    };
    // A wall on the top layer between the two pads: under it, and up again.
    b.pads = vec![through.clone(), pad(2.0, 10.0, 1, 0)];
    b.keepouts = vec![keepout((8.6, 8.8), (-1.0, 21.0), vec![LayerId(0)])];
    b.keepouts[0].vias = false;
    let res = route(&b, RouteOptions::default());
    assert_eq!(res.failed, vec![]);
    assert_drc_clean(&b, &res);
    assert!(!res.vias.is_empty());
    let r = &b.rules;
    let least = r.hole_to_hole + r.via_drill / 2 - r.min_annular_ring;
    for v in &res.vias {
        assert!(through.shape.distance(through.at, v.at) >= least as f64);
    }
}

/// With the pad's drill known (`.kicad_pcb`), vias keep exactly `hole_to_hole` from the hole,
/// which leaves them more room than the guess from the pad's ring.
#[test]
fn vias_keep_off_known_pad_holes() {
    let mut b = board(2);
    b.nets = vec![Net::new(NetId(1), "A")];
    let through = Pad {
        layers: vec![LayerId(0), LayerId(1)],
        drill: Some(mm(0.4)),
        clearance: None,
        ..pad(10.0, 10.0, 1, 0)
    };
    b.pads = vec![through.clone(), pad(2.0, 10.0, 1, 0)];
    b.keepouts = vec![keepout((8.6, 8.8), (-1.0, 21.0), vec![LayerId(0)])];
    b.keepouts[0].vias = false;
    let res = route(&b, RouteOptions::default());
    assert_eq!(res.failed, vec![]);
    assert_drc_clean(&b, &res);
    assert!(!res.vias.is_empty());
    let r = &b.rules;
    let reach = through.hole_reach(r.via_drill, r.hole_to_hole).unwrap();
    for v in &res.vias {
        let d = ((v.at.x - through.at.x) as f64).hypot((v.at.y - through.at.y) as f64);
        assert!(
            d >= reach as f64,
            "via at {:?} is {d} nm from the hole",
            v.at
        );
    }
}

/// A net with one pad and a plane still needs its via; a through-hole pad needs nothing.
#[test]
fn one_pad_and_a_plane() {
    let mut b = board_with_planes();
    b.pads = vec![pad(5.0, 5.0, 1, 0), pad(9.0, 9.0, 2, 0)];
    b.pads[1].layers = (0..4).map(LayerId).collect();
    let res = route(&b, RouteOptions::default());
    assert_eq!(res.routed, [NetId(1)]);
    assert_eq!(res.vias.len(), 1);
}

/// A plane cut in two by its outline: the pads on the island are joined to the rest by a
/// track on another layer.
#[test]
fn split_planes_are_joined() {
    let mut b = board_with_planes();
    let through = |x, y, net| Pad {
        layers: (0..4).map(LayerId).collect(),
        ..pad(x, y, net, 0)
    };
    b.pads = vec![through(4.0, 10.0, 1), through(16.0, 10.0, 1)];
    b.planes[0].holes = vec![keepout((9.0, 11.0), (-1.0, 21.0), vec![]).outline];
    let mut open = b.clone();
    assert_eq!(drc::check(&open).unconnected, 1);
    let res = route(&b, RouteOptions::default());
    assert_drc_clean(&b, &res);
    res.apply(&mut open);
    assert!(open.tracks.iter().all(|t| !b.is_plane_layer(t.layer)));
}

/// Nets with planes are routed the same in lockstep (GPU) batches and on threads.
#[test]
fn planes_match_in_every_mode() {
    let b = board_with_planes();
    for (margin, connections) in [(None, false), (Some(3), false), (None, true)] {
        let options = RouteOptions {
            window_margin: margin,
            connections,
            ..Default::default()
        };
        let want = route(&b, options.clone());
        assert_eq!(want.failed, vec![]);
        let lockstep = crate::SweepSolver {
            batched: true,
            ..Default::default()
        };
        let got = pollster::block_on(Router::new(lockstep, options.clone()).route(&b)).unwrap();
        let threads = pollster::block_on(
            Router::new(CpuSolver::default(), options)
                .with_executor(Arc::new(Threads(3)))
                .route(&b),
        )
        .unwrap();
        for other in [got, threads] {
            assert_eq!(other.tracks, want.tracks, "{margin:?} {connections}");
            assert_eq!(other.vias, want.vias, "{margin:?} {connections}");
        }
    }
}

/// What `res` leaves open and that the rest is clean; the same in lockstep (GPU) batches.
fn assert_open(b: &Board, options: RouteOptions, failed: &[u32], unconnected: usize) -> Board {
    let res = route(b, options.clone());
    assert_eq!(
        res.failed,
        failed.iter().map(|&n| NetId(n)).collect::<Vec<_>>()
    );
    let lockstep = crate::SweepSolver {
        batched: true,
        ..Default::default()
    };
    let sweep = pollster::block_on(Router::new(lockstep, options).route(b)).unwrap();
    assert_eq!((&sweep.tracks, &sweep.vias), (&res.tracks, &res.vias));
    let mut routed = b.clone();
    res.apply(&mut routed);
    let r = drc::check(&routed);
    assert_eq!(r.unconnected, unconnected);
    assert!(r.violations.is_empty() && r.errors() == 0, "{r:#?}");
    routed
}

/// A pad in a cage does not take its net with it: the other pads are connected, also when
/// the pad in the cage is the one the search would start from.
#[test]
fn an_unreachable_pad_leaves_the_rest_of_its_net() {
    for caged in 0..4 {
        let mut b = board(1);
        b.nets = vec![Net::new(NetId(1), "A")];
        for (x, y) in [(5.0, 5.0), (15.0, 5.0), (5.0, 15.0), (15.0, 15.0)] {
            b.pads.push(pad(x, y, 1, 0));
        }
        let (x, y) = [(5.0, 5.0), (15.0, 5.0), (5.0, 15.0), (15.0, 15.0)][caged];
        for (dx, dy, w, h) in [
            (-2.0, 0.0, 0.5, 4.5),
            (2.0, 0.0, 0.5, 4.5),
            (0.0, -2.0, 4.5, 0.5),
            (0.0, 2.0, 4.5, 0.5),
        ] {
            let mut wall = pad(x + dx, y + dy, 1, 0);
            wall.net = None;
            wall.shape = PadShape::Rect { w: mm(w), h: mm(h) };
            b.pads.push(wall);
        }
        for connections in [false, true] {
            let options = RouteOptions {
                connections,
                ..Default::default()
            };
            let res = route(&b, options.clone());
            assert_eq!(res.failed, [NetId(1)]);
            if !connections {
                assert_open(&b, options, &[1], 1);
            }
        }
    }
}

/// One layer, two nets that have to cross: one connection is given up, not two nets.
#[test]
fn an_unsolvable_conflict_costs_one_connection() {
    let mut b = board(1);
    b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
    // The outer pads are too close to the edge to go around them.
    b.pads = vec![
        pad(0.8, 10.0, 1, 0),
        pad(19.2, 10.0, 1, 0),
        pad(10.0, 0.8, 2, 0),
        pad(10.0, 19.2, 2, 0),
        pad(14.0, 4.0, 2, 0),
        pad(14.0, 16.0, 2, 0),
    ];
    let options = RouteOptions {
        stall_iterations: 5,
        ..Default::default()
    };
    let res = route(&b, options.clone());
    assert_eq!((res.failed.len(), res.conflicts), (1, 1));
    let failed = res.failed[0].0;
    assert_open(&b, options, &[failed], 1);
}

/// Crowded boards that do not converge: negotiating again never connects less, and on some of
/// them more.
#[test]
fn negotiating_again_connects_more() {
    let (mut gained, mut open_once) = (0, 0);
    for variant in 1..=12u64 {
        let mut b = board(1);
        b.nets = (1..=11)
            .map(|n| Net::new(NetId(n), format!("N{n}")))
            .collect();
        // One pad per field of a 5 x 5 raster, in a pseudo-random order.
        let mut fields: Vec<u64> = (0..25).collect();
        fields.sort_by_key(|&f| (variant * 7919 + f * 104_729).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        for (i, f) in fields.into_iter().take(22).enumerate() {
            let (x, y) = (2.0 + 4.0 * (f % 5) as f64, 2.0 + 4.0 * (f / 5) as f64);
            b.pads.push(pad(x, y, i as u32 / 2 + 1, 0));
        }
        let open = |renegotiations| {
            let options = RouteOptions {
                renegotiations,
                stall_iterations: 5,
                push_passes: 0,
                // It happens to connect some, too, and not the same ones.
                cleanup_passes: 0,
                ..Default::default()
            };
            let res = route(&b, options);
            let mut routed = b.clone();
            res.apply(&mut routed);
            let r = drc::check(&routed);
            assert!(r.violations.is_empty() && r.errors() == 0, "{r:#?}");
            r.unconnected
        };
        let (once, again) = (open(0), open(3));
        assert!(again <= once, "board {variant}: {once} -> {again}");
        gained += once - again;
        open_once += once;
    }
    assert!(gained > 0, "{open_once} open");
}

/// 0.4 mm pitch, 0.2 mm pins, track and clearance: no room to spare, so the jogs of a row
/// fit next to each other only in one order (ADR-0009). A net with wide tracks is necked
/// down at its pins and only there.
#[test]
fn pins_without_room_to_spare_are_reached() {
    let shifts = [0.0, 0.03, 0.07, 0.1, 0.13, 0.16];
    for (shift, wide) in shifts.iter().flat_map(|&s| [(s, false), (s, true)]) {
        let mut b = board(2);
        b.nets = (1..=8)
            .map(|n| Net::new(NetId(n), format!("N{n}")))
            .collect();
        if wide {
            b.nets[3].track_width = Some(mm(0.3));
        }
        for n in 1..=8 {
            let x = 7.0 + shift + 0.4 * n as f64;
            for y in [5.0 + shift, 15.0 + shift] {
                let mut p = pad(x, y, n, 0);
                p.shape = PadShape::Rect {
                    w: mm(0.2),
                    h: mm(0.8),
                };
                b.pads.push(p);
            }
        }
        let routed = assert_open(&b, RouteOptions::default(), &[], 0);
        let length = |width| {
            let tracks = routed.tracks.iter().filter(|t| t.net == NetId(4));
            let tracks: Vec<Track> = tracks.filter(|t| t.width == width).cloned().collect();
            sigil_core::board::tracks_length(&tracks)
        };
        if wide {
            assert!(length(mm(0.2)) > 0 && length(mm(0.2)) < length(mm(0.3)));
        }
    }
}

/// Connector pads that reach over the board edge: their centres are too close to it for a
/// track, the inner part of their copper is not.
#[test]
fn pads_over_the_edge_are_reached_inside() {
    let mut b = board(1);
    b.nets = vec![Net::new(NetId(1), "A")];
    b.pads = vec![pad(0.0, 5.0, 1, 0), pad(20.0, 15.0, 1, 0)];
    for p in &mut b.pads {
        p.shape = PadShape::Rect {
            w: mm(3.0),
            h: mm(1.0),
        };
    }
    assert_open(&b, RouteOptions::default(), &[], 0);
}

/// Net 2 runs from edge to edge between the pads of net 1, which is open. Joining net 1
/// pushes net 2 around one of the pads if there is room; if there is none, nothing changes.
#[test]
fn a_connection_pushes_another_net_aside() {
    for way_around in [true, false] {
        let mut b = board(1);
        b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
        let (left, right) = if way_around { (4.0, 16.0) } else { (0.8, 19.2) };
        b.pads = vec![
            pad(left, 10.0, 1, 0),
            pad(right, 10.0, 1, 0),
            pad(10.0, 0.8, 2, 0),
            pad(10.0, 19.2, 2, 0),
        ];
        let options = RouteOptions::default();
        let mut grid = prepare_grid(&b, &options, "cpu").unwrap();
        let bans = PadBans::new(&grid, &b, &options, &[]);
        let mut nets = net_states(&grid, &b, &bans, &options, &[]);
        let mut cong = Congestion::new(&mut grid, bans, options.present_factor);
        let mut router = Router::new(CpuSolver::default(), options);
        let at = |id| nets.iter().position(|n| n.id == NetId(id)).unwrap();
        let (one, two) = (at(1), at(2));
        let search = Search {
            via_cost: 30,
            margin: None,
            pathfinder: false,
        };
        let straight =
            pollster::block_on(router.search_net(&mut grid, &mut cong, &nets[two], search));
        let straight = straight.found.unwrap();
        install(&mut grid, &b, &mut cong, &mut nets[two], Some(straight));
        (nets[one].routed, nets[one].open) = (true, 1);

        let before = (nets[two].paths.clone(), grid.cost.clone(), cong.occ.clone());
        let moves = vec![Move::Join(one, loose_ends(&nets[one])[0])];
        let goal = Goal {
            search_via: 30,
            via_value: 30.0,
            present: 50.0,
            max_searches: 24,
            max_nets: 12,
            slack: 0.0,
            max_missing: None,
        };
        let mut out = RouteResult::default();
        let push = router.push_all(
            &mut grid,
            &b,
            &mut nets,
            &mut cong,
            &mut [],
            moves,
            goal,
            (crate::Stage::Pushing, 0),
            &mut out,
        );
        let taken = pollster::block_on(push).unwrap();
        assert_eq!(taken, way_around as usize);
        assert_eq!(nets[one].open, !way_around as usize);
        assert_eq!(nets[two].open, 0);
        if way_around {
            assert_ne!(nets[two].paths, before.0);
            // Nobody's line is in a footprint of the other.
            for net in &nets {
                let mut line = net.paths.iter().flatten();
                assert!(line.all(|&c| cong.occ[c as usize] == 1));
            }
        } else {
            assert!(nets[one].paths.is_empty());
            let after = (nets[two].paths.clone(), grid.cost, cong.occ);
            assert!(after == before, "a move that does not pay left a trace");
        }
    }
}

/// Net 1 dives under net 2. Taking out one of its vias pushes net 2 around a pad of net 1
/// and saves both vias; with no room for that, nothing changes. Nor does
/// it when more connections are missing on the board (net 3 is not routed) than may be.
#[test]
fn a_via_is_saved_by_pushing_another_net_aside() {
    for (way_around, max_missing) in [
        (true, None),
        (true, Some(1)),
        (true, Some(0)),
        (false, None),
    ] {
        let pays = way_around && max_missing != Some(0);
        let mut b = board(2);
        b.nets = vec![
            Net::new(NetId(1), "A"),
            Net::new(NetId(2), "B"),
            Net::new(NetId(3), "C"),
        ];
        let (left, right) = if way_around { (4.0, 16.0) } else { (0.8, 19.2) };
        b.pads = vec![
            pad(left, 10.0, 1, 0),
            pad(right, 10.0, 1, 0),
            pad(10.0, 0.8, 2, 0),
            pad(10.0, 19.2, 2, 0),
            pad(1.0, 1.0, 3, 0),
            pad(19.0, 1.0, 3, 0),
        ];
        let options = RouteOptions::default();
        let mut grid = prepare_grid(&b, &options, "cpu").unwrap();
        let bans = PadBans::new(&grid, &b, &options, &[]);
        let mut nets = net_states(&grid, &b, &bans, &options, &[]);
        let mut cong = Congestion::new(&mut grid, bans, 1e6);
        let mut router = Router::new(CpuSolver::default(), options);
        let at = |id| nets.iter().position(|n| n.id == NetId(id)).unwrap();
        let (one, two) = (at(1), at(2));
        for (k, via_cost) in [(two, 10_000), (one, 30)] {
            let search = Search {
                via_cost,
                margin: None,
                pathfinder: false,
            };
            let found = router.search_net(&mut grid, &mut cong, &nets[k], search);
            let found = pollster::block_on(found).found.unwrap();
            install(&mut grid, &b, &mut cong, &mut nets[k], Some(found));
        }
        let vias = |net: &super::nets::NetState| net.vias.len() / 2;
        assert_eq!((vias(&nets[one]), vias(&nets[two])), (2, 0));

        let before = nets[two].paths.clone();
        let occupied = (cong.occ.clone(), cong.vocc.clone());
        let moves = vec![Move::Via(one, nets[one].vias[0])];
        let goal = Goal {
            search_via: 200,
            via_value: 200.0,
            present: 50.0,
            max_searches: 24,
            max_nets: 12,
            slack: 0.0,
            max_missing,
        };
        let mut out = RouteResult::default();
        let push = router.push_all(
            &mut grid,
            &b,
            &mut nets,
            &mut cong,
            &mut [],
            moves,
            goal,
            (crate::Stage::Pushing, 0),
            &mut out,
        );
        let taken = pollster::block_on(push).unwrap();
        assert_eq!(taken, pays as usize);
        assert_eq!(vias(&nets[one]), if pays { 0 } else { 2 });
        assert_eq!((nets[one].open, nets[two].open), (0, 0));
        assert_eq!(nets[two].paths == before, !pays);
        assert_eq!((cong.occ, cong.vocc) == occupied, !pays);
    }
}

/// A board with two rows of 0.4 mm pitch pins `wide` mm wide, that are to be connected, and
/// with tracks and clearances of 0.2 mm.
fn pin_rows(pins: u32, wide: f64, shift: f64) -> Board {
    let mut b = board(2);
    b.nets = (1..=pins)
        .map(|n| Net::new(NetId(n), format!("N{n}")))
        .collect();
    for n in 1..=pins {
        for y in [5.0 + shift, 15.0 + shift] {
            let mut p = pad(5.0 + shift + 0.4 * n as f64, y, n, 0);
            p.shape = PadShape::Rect {
                w: mm(wide),
                h: mm(0.8),
            };
            b.pads.push(p);
        }
    }
    b
}

/// A long row without room to spare: each jog has to be further out than the one before it.
#[test]
fn long_rows_of_pins_are_reached() {
    assert_open(&pin_rows(11, 0.2, 0.0), RouteOptions::default(), &[], 0);
}

/// Pins 0.19 mm apart need a track narrower than the default one, which is only used when
/// it is allowed.
#[test]
fn pins_too_close_for_the_default_width_need_a_neck() {
    let b = pin_rows(6, 0.21, 0.1);
    let closed = route(&b, RouteOptions::default());
    assert!(!closed.failed.is_empty());
    let options = RouteOptions {
        neck_width: Some(mm(0.15)),
        ..Default::default()
    };
    let routed = assert_open(&b, options, &[], 0);
    let narrow: Vec<Track> = (routed.tracks.iter())
        .filter(|t| t.width < mm(0.2))
        .cloned()
        .collect();
    // As wide as fits, and only near the pins.
    assert!(!narrow.is_empty() && narrow.iter().all(|t| t.width >= mm(0.18)));
    assert!(narrow.iter().all(|t| {
        [5.1, 15.1]
            .iter()
            .any(|&y| (t.start.y - mm(y)).abs() < mm(3.0))
    }));
}

/// A pad that can only be left around a corner: between two walls, with a third one in front.
#[test]
fn a_pad_is_left_around_a_corner() {
    let mut b = board(1);
    b.nets = vec![Net::new(NetId(1), "A")];
    let mut small = pad(10.07, 10.07, 1, 0);
    small.shape = PadShape::Rect {
        w: mm(0.8),
        h: mm(0.2),
    };
    b.pads = vec![small, pad(4.0, 16.0, 1, 0)];
    // Walls: left, above and below with 0.01 mm to spare, and in front.
    for (x, y, w, h) in [
        (-0.9, 0.0, 0.2, 1.0),
        (-0.1, 0.41, 1.4, 0.2),
        (-0.1, -0.41, 1.4, 0.2),
        (1.31, -0.3, 0.2, 1.6),
    ] {
        let mut wall = pad(10.07 + x, 10.07 + y, 1, 0);
        wall.net = None;
        wall.shape = PadShape::Rect { w: mm(w), h: mm(h) };
        b.pads.push(wall);
    }
    assert_open(&b, RouteOptions::default(), &[], 0);
}

/// Stopping at any moment leaves copper without faults, only less of it; a watch that never
/// stops changes nothing.
#[test]
fn a_stopped_route_is_still_clean() {
    use std::{cell::RefCell, ops::ControlFlow, rc::Rc};

    for (b, threads) in [
        (pin_rows(12, 0.2, 0.0), 1),
        (pin_rows(12, 0.2, 0.0), 3),
        (board_with_planes(), 1),
    ] {
        let run = |limit: usize| {
            let seen = Rc::new(RefCell::new(Vec::new()));
            let log = seen.clone();
            let mut router = Router::new(CpuSolver::default(), RouteOptions::default())
                .with_executor(Arc::new(Threads(threads)))
                .with_watch(Box::new(move |p| {
                    log.borrow_mut().push(*p);
                    if log.borrow().len() > limit {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                }));
            let res = pollster::block_on(router.route(&b)).unwrap();
            (res, seen.take())
        };
        let (full, seen) = run(usize::MAX);
        let plain = route(&b, RouteOptions::default());
        assert!(!full.stopped);
        assert_eq!((&full.tracks, &full.vias), (&plain.tracks, &plain.vias));
        assert!(seen.len() > 3, "{seen:?}");
        for limit in 0..seen.len() {
            let (res, calls) = run(limit);
            assert!(res.stopped);
            assert_eq!(calls.len(), limit + 1, "asked again after the stop");
            let mut routed = b.clone();
            res.apply(&mut routed);
            let report = drc::check(&routed);
            assert!(report.violations.is_empty(), "{limit}: {report:?}");
            assert_eq!(report.errors(), 0, "{limit}: {report:?}");
            // At the first call nothing is routed yet.
            assert!(limit > 0 || res.routed.is_empty());
        }
    }
}

/// A row of fine-pitch pins turned by 45°: the boxes around the pads overlap, the pads do not.
#[test]
fn a_row_of_pins_at_45_degrees_is_routed() {
    let mut b = board(2);
    let k = std::f64::consts::FRAC_1_SQRT_2;
    let turn =
        |along: f64, beside: f64| Point::new(mm(k * (along + beside)), mm(k * (beside - along)));
    let half = (0.3, 0.075);
    for i in 0..5u32 {
        let n = i + 1;
        b.nets.push(Net::new(NetId(n), format!("N{n}")));
        let at = turn(0.0, 0.5 * i as f64);
        let mut pin = pad(8.0, 8.0, n, 0);
        pin.at = Point::new(pin.at.x + at.x, pin.at.y + at.y);
        pin.shape = PadShape::Polygon {
            points: vec![
                turn(-half.0, -half.1),
                turn(half.0, -half.1),
                turn(half.0, half.1),
                turn(-half.0, half.1),
            ],
            grow: 0,
        };
        b.pads.push(pin);
        b.pads
            .push(pad(13.0 + i as f64, 3.0 + 2.0 * i as f64, n, 0));
    }
    let res =
        pollster::block_on(Router::new(CpuSolver::default(), RouteOptions::default()).route(&b))
            .unwrap();
    (b.tracks, b.vias) = (res.tracks, res.vias);
    let report = drc::check(&b);
    assert!(report.is_clean(), "{report:?}");
}

/// Bans that stay in force between two searches (`Congestion::keep_bans`) give every net the same
/// costs as putting them back each time, for nets of one class, of several and of none.
#[test]
fn kept_bans_give_the_same_costs() {
    let mut b = board(2);
    b.nets = (1..=6)
        .map(|n| Net::new(NetId(n), format!("N{n}")))
        .collect();
    for (k, net) in b.nets.iter_mut().enumerate() {
        match k {
            0..=2 => net.track_width = Some(mm(0.8)),
            3 => net.clearance = Some(mm(0.7)),
            _ => {}
        }
    }
    b.pads = (0..12u32)
        .map(|i| {
            let (x, y) = (2.0 + (i % 4) as f64 * 1.3, 3.0 + (i / 4) as f64 * 1.3);
            pad(x, y, i % 6 + 1, (i % 2) as u8)
        })
        .collect();
    let options = RouteOptions::default();
    let mut grid = prepare_grid(&b, &options, "cpu").unwrap();
    let bans = PadBans::new(&grid, &b, &options, &[]);
    let nets = net_states(&grid, &b, &bans, &options, &[]);
    let mut cong = Congestion::new(&mut grid, bans, options.present_factor);
    let nobody = (grid.cost.clone(), grid.via_penalty.clone());
    let (mut lazy_grid, mut lazy) = (grid.clone(), cong.clone());
    lazy.keep_bans = true;
    let mut different = 0;
    for step in [0, 1, 1, 3, 4, 0, 5, 2, 3, 3, 0, 2] {
        let net = &nets[step];
        cong.lift(&mut grid, net);
        lazy.lift(&mut lazy_grid, net);
        assert!(grid.cost == lazy_grid.cost, "costs for {:?}", net.id);
        assert!(grid.via_penalty == lazy_grid.via_penalty, "vias");
        cong.put_back(&mut grid, net);
        lazy.put_back(&mut lazy_grid, net);
        different += (grid.cost != lazy_grid.cost) as u32;
        assert!(nobody.0 == grid.cost && nobody.1 == grid.via_penalty);
    }
    assert!(different > 0, "no class had any bans");
    lazy.settle(&mut lazy_grid);
    assert!(nobody.0 == lazy_grid.cost && nobody.1 == lazy_grid.via_penalty);
}

/// A gap in a wall that lies between two lines of the usual grid: the router takes a finer one by
/// itself, but not where a pitch is asked for or where the usual one does.
#[test]
fn a_finer_grid_reaches_through_a_narrow_gap() {
    let mut b = board(1);
    let r = &b.rules;
    let usual = (r.track_width + r.clearance) / 2;
    // Just enough room for a track, and a bit more than half a cell for its centre.
    let gap = (r.track_width + 2 * r.clearance + usual * 6 / 10) as f64 / 1e6;
    let mut needed = 0;
    for step in 0..8 {
        let left = 9.0 + step as f64 * usual as f64 / 8e6;
        b.nets = vec![Net::new(NetId(1), "A")];
        b.pads = vec![pad(10.0, 4.0, 1, 0), pad(10.0, 16.0, 1, 0)];
        let layer = vec![LayerId(0)];
        b.keepouts = vec![
            keepout((0.0, left), (9.0, 11.0), layer.clone()),
            keepout((left + gap, 20.0), (9.0, 11.0), layer),
        ];
        let asked = RouteOptions {
            pitch: Some(usual),
            ..Default::default()
        };
        needed += (route(&b, asked).failed.len() == 1) as u32;
        let res = route(&b, RouteOptions::default());
        assert_eq!(res.routed.len(), 1, "gap from {left}");
        assert_drc_clean(&b, &res);
    }
    assert!(needed > 0 && needed < 8, "{needed} gaps between the lines");
}

/// Pads that ask for more room than their nets, and holes that ask for more than the ring of a via
/// gives: the router keeps both, the DRC sees both, and vias come out as big as they were asked for.
#[test]
fn room_of_pads_and_holes() {
    let mut b = board(2);
    b.nets = (1..=3)
        .map(|n| Net::new(NetId(n), format!("N{n}")))
        .collect();
    let mut wide = pad(10.0, 10.0, 3, 0);
    wide.clearance = Some(mm(1.5));
    b.pads = vec![
        pad(4.0, 10.0, 1, 0),
        pad(16.0, 10.0, 1, 0),
        // Has to change the layer.
        pad(7.0, 4.0, 2, 0),
        pad(7.0, 16.0, 2, 1),
        wide,
    ];
    b.rules.clearance = mm(0.15);
    b.rules.via_diameter = mm(0.5);
    b.rules.via_drill = mm(0.3);
    let short = route(&b, RouteOptions::default());
    b.rules.hole_clearance = mm(0.3);
    let res = route(&b, RouteOptions::default());
    assert!(res.failed.is_empty() && !res.vias.is_empty());
    assert!(res.vias.iter().all(|v| v.diameter == mm(0.5)));
    assert_drc_clean(&b, &res);

    // The DRC does look at it.
    let mut near = b.clone();
    near.pads[4].clearance = None;
    near.rules.hole_clearance = 0;
    assert_drc_clean(&near, &short);
    near.vias = vec![sigil_core::Via {
        at: Point::new(mm(3.09), mm(10.0)),
        diameter: mm(0.5),
        drill: mm(0.3),
        from: LayerId(0),
        to: LayerId(1),
        net: NetId(2),
    }];
    let clean = |b: &Board| drc::check(b).violations.is_empty();
    assert!(clean(&near));
    near.rules.hole_clearance = mm(0.3);
    assert!(!clean(&near), "0.26 mm from the hole to the pad");
}

/// Two contacts that ask for more room than there is between them can still be reached.
#[test]
fn pads_closer_than_they_ask_for_are_reached() {
    let mut b = board(1);
    b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
    b.pads = vec![
        pad(8.0, 10.0, 1, 0),
        pad(10.0, 10.0, 2, 0),
        pad(2.0, 10.0, 1, 0),
        pad(18.0, 10.0, 2, 0),
    ];
    for p in &mut b.pads[..2] {
        p.clearance = Some(mm(2.5));
    }
    let res = route(&b, RouteOptions::default());
    assert_eq!(res.routed.len(), 2);
}

/// Three tracks through a gap for two: with a lower minimum on the board they are laid narrower,
/// and have the width of the class again where there is room.
#[test]
fn narrower_tracks_where_room_is_missing() {
    let mut b = board(1);
    b.nets = (1..=3)
        .map(|n| Net::new(NetId(n), format!("N{n}")))
        .collect();
    for n in 1..=3 {
        let x = 7.0 + n as f64 * 1.5;
        b.pads.push(pad(x, 3.0, n, 0));
        b.pads.push(pad(x, 17.0, n, 0));
    }
    let (wide, gap) = (mm(0.5), mm(0.2));
    (b.rules.track_width, b.rules.clearance) = (wide, gap);
    // Between tracks of 0.5 mm there is room for two, of 0.4 mm for three.
    let half = (3 * mm(0.4) + 4 * gap + mm(0.28)) as f64 / 2e6;
    b.keepouts = vec![
        keepout((0.0, 10.0 - half), (8.0, 12.0), vec![LayerId(0)]),
        keepout((10.0 + half, 20.0), (8.0, 12.0), vec![LayerId(0)]),
    ];
    let res = route(&b, RouteOptions::default());
    assert_eq!(res.failed.len(), 1);
    assert!(res.tracks.iter().all(|t| t.width == wide));

    b.rules.min_track_width = Some(mm(0.3));
    let res = route(&b, RouteOptions::default());
    assert!(res.failed.is_empty(), "{:?}", res.failed);
    assert_drc_clean(&b, &res);
    let widths: Vec<_> = res.tracks.iter().map(|t| t.width).collect();
    assert!(widths.contains(&mm(0.4)) && widths.contains(&wide));
    assert!(widths.iter().all(|&w| w >= mm(0.4)));
}

/// Copper without a net is kept clear of, also by the net of a pad it touches. Only where it leaves no
/// way to that pad, as an antenna on its feed, tracks may touch it.
#[test]
fn drawn_copper_is_kept_clear_of() {
    let drawn = |x: f64, y: f64, w: f64, h: f64| Pad {
        net: None,
        shape: PadShape::Rect { w: mm(w), h: mm(h) },
        ..pad(x, y, 1, 0)
    };
    let mut b = board(2);
    b.nets = (1..=2)
        .map(|n| Net::new(NetId(n), format!("N{n}")))
        .collect();
    b.pads = vec![
        pad(4.0, 10.0, 1, 0),
        pad(16.0, 10.0, 1, 0),
        pad(10.0, 3.0, 2, 0),
        pad(10.0, 17.0, 2, 0),
        drawn(10.0, 10.0, 6.0, 1.0),
        // Beside the pad, which can be left on the other sides.
        drawn(4.0, 11.0, 0.5, 2.0),
    ];
    let res = route(&b, RouteOptions::default());
    assert!(res.failed.is_empty());
    assert_drc_clean(&b, &res);

    b.pads[5] = drawn(4.0, 10.0, 3.0, 3.0);
    let res = route(&b, RouteOptions::default());
    assert!(res.failed.is_empty(), "the feed is reached");
    assert!(b.pads[5].net.is_none());
}

fn route_only(b: &Board, only: &[usize]) -> RouteResult {
    let options = RouteOptions {
        only: Some(only.to_vec()),
        ..Default::default()
    };
    let res = route(b, options);
    let mut routed = b.clone();
    res.apply(&mut routed);
    let r = drc::check(&routed);
    assert!(r.violations.is_empty(), "{r:#?}");
    res
}

fn nets_of(res: &RouteResult) -> Vec<u32> {
    let vias = res.vias.iter().map(|v| v.net.0);
    let mut nets: Vec<u32> = res.tracks.iter().map(|t| t.net.0).chain(vias).collect();
    nets.sort_unstable();
    nets.dedup();
    nets
}

fn selected(connections: usize, open: usize) -> Option<crate::Selected> {
    Some(crate::Selected {
        connections,
        open,
        cut: 0,
    })
}

/// Only the lines of the net that end at a selected pad are routed: to the neighbours in a row of pads.
#[test]
fn only_the_connections_of_selected_pads_are_routed() {
    let mut b = board(2);
    b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
    b.pads = [2.0, 6.0, 11.0, 17.0].map(|x| pad(x, 10.0, 1, 0)).to_vec();
    b.pads.extend([pad(8.0, 4.0, 2, 0), pad(8.0, 16.0, 2, 0)]);
    let left = |res: &RouteResult| {
        let mut b = b.clone();
        res.apply(&mut b);
        drc::check(&b).unconnected
    };
    assert_eq!(left(&RouteResult::default()), 4);
    for (only, connections) in [
        (vec![0], 1),
        (vec![1], 2),
        (vec![0, 1], 2),
        (vec![3], 1),
        (vec![0, 3], 2),
        (vec![0, 1, 2, 3], 3),
    ] {
        let res = route_only(&b, &only);
        assert_eq!(res.selected, selected(connections, 0), "{only:?}");
        assert_eq!((left(&res), nets_of(&res)), (4 - connections, vec![1]));
        assert_eq!((res.routed.clone(), res.failed.len()), (vec![NetId(1)], 0));
    }
    // What is joined already is not open, and copper that is there is used and not crossed.
    b.tracks = vec![track((2.0, 10.0), (6.0, 10.0), 0, 1)];
    let res = route_only(&b, &[0]);
    assert_eq!(res.selected, selected(0, 0), "the line is at the other end");
    assert_eq!(route_only(&b, &[1]).selected, selected(1, 0));
    b.tracks.push(track((6.0, 10.0), (17.0, 10.0), 0, 1));
    let res = route_only(&b, &[0, 1]);
    assert_eq!((res.selected, res.tracks.len()), (selected(0, 0), 0));
    let res = route_only(&b, &[4]);
    assert_eq!((res.selected, nets_of(&res)), (selected(1, 0), vec![2]));
}

/// A selected pad is connected to the plane, the other pads of that net are left alone.
#[test]
fn a_selected_pad_gets_its_way_into_the_plane() {
    for kind in [sigil_core::LayerKind::Plane, sigil_core::LayerKind::Signal] {
        let mut b = board_with_planes();
        b.layers
            .iter_mut()
            .skip(1)
            .take(2)
            .for_each(|l| l.kind = kind);
        let res = route_only(&b, &[0]);
        assert_eq!((res.selected, nets_of(&res)), (selected(1, 0), vec![1]));
        assert_eq!(res.vias.len(), 1);
        let a = b.pads.iter().position(|p| p.net == Some(NetId(3)));
        let of_a = route_only(&b, &[a.unwrap()]);
        assert_eq!((of_a.selected, nets_of(&of_a)), (selected(1, 0), vec![3]));
        // Then it is done, and the other pads of the net are not its business.
        res.apply(&mut b);
        assert_eq!(route_only(&b, &[0]).selected, selected(0, 0));
    }
}

/// Pads that a pour on a signal layer joins are not open. The router, which does not rely on pours, must
/// not join them with tracks when something else is selected.
#[test]
fn pours_join_pads_that_are_not_selected() {
    let mut b = board(2);
    b.nets = vec![Net::new(NetId(1), "GND"), Net::new(NetId(2), "A")];
    b.planes = vec![plane(1, 0)];
    b.pads = vec![
        pad(3.0, 3.0, 1, 0),
        pad(17.0, 3.0, 1, 0),
        pad(17.0, 17.0, 1, 0),
        pad(3.0, 10.0, 2, 0),
        pad(12.0, 10.0, 2, 0),
    ];
    let res = route_only(&b, &[3]);
    assert_eq!((res.selected, nets_of(&res)), (selected(1, 0), vec![2]));
    assert_eq!(route_only(&b, &[0, 1]).selected, selected(0, 0));
}

/// A track that is wanted cuts a pour in two. What the pour joined is routed again at a selected pad.
#[test]
fn what_a_selection_cuts_out_of_pours_is_routed() {
    let mut b = board(2);
    b.nets = vec![Net::new(NetId(1), "GND"), Net::new(NetId(2), "A")];
    b.planes = vec![plane(1, 0)];
    b.pads = vec![
        pad(3.0, 10.0, 1, 0),
        pad(17.0, 10.0, 1, 0),
        pad(10.0, 1.0, 2, 0),
        pad(10.0, 19.0, 2, 0),
    ];
    let res = route_only(&b, &[2]);
    assert_eq!((res.selected, nets_of(&res)), (selected(1, 0), vec![2]));
    let res = route_only(&b, &[0, 2]);
    let both = crate::Selected {
        connections: 2,
        open: 0,
        cut: 1,
    };
    assert_eq!((res.selected, nets_of(&res)), (Some(both), vec![1, 2]));
}
