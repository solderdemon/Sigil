//! Micro-benchmarks of the CPU solver on a synthetic board (`cargo bench -p sigil-router`).
//!
//! The grid is the one of the GPU parity test, with a wall that has a gap, preferred
//! directions, via penalties and expensive cells, so that every term of `step_cost` is on the
//! path. For whole boards use `sigil bench <dsn>` (it also reports the time per stage).

use criterion::{Criterion, black_box, criterion_group, criterion_main};
use sigil_core::{LayerId, Point, Rect, mm};
use sigil_router::{CpuSolver, RoutingGrid, WaveRequest, WavefrontSolver};

fn grid(bend_cost: u32) -> RoutingGrid {
    let area = Rect::new(Point::new(0, 0), Point::new(mm(30.0), mm(20.0)));
    let mut grid = RoutingGrid::new(area, mm(0.1), 4).unwrap();
    grid.block_rect(
        Rect::new(Point::new(mm(15.0), 0), Point::new(mm(15.2), mm(18.0))),
        LayerId(0),
    );
    grid.block_rect(
        Rect::new(Point::new(mm(15.0), 0), Point::new(mm(15.2), mm(20.0))),
        LayerId(1),
    );
    for i in (0..grid.len()).step_by(7) {
        if grid.cost[i] != u32::MAX {
            grid.cost[i] = 3;
        }
    }
    for i in (0..grid.len()).step_by(5) {
        grid.via_penalty[i] = 25;
    }
    grid.dir_extra = vec![0, 15, 15, 0, 0, 0, 0, 7];
    grid.bend_cost = bend_cost;
    grid
}

fn solver(c: &mut Criterion) {
    let mut group = c.benchmark_group("cpu_solver");
    group.sample_size(20);
    for (name, bend) in [("plain", 0), ("bend", 4)] {
        let grid = grid(bend);
        let from = grid.cell_of(Point::new(mm(1.0), mm(1.0)), LayerId(0));
        let to = grid.cell_of(Point::new(mm(28.0), mm(18.0)), LayerId(0));
        let full = WaveRequest {
            net: 0,
            sources: vec![from],
            via_cost: 10,
            targets: vec![],
            min_step: 0,
            window: None,
        };
        // Goal-directed (A*): stops at the nearest target.
        let goal = WaveRequest {
            targets: vec![to],
            min_step: 1,
            ..full.clone()
        };
        // A window around both ends (the pitch is 0.1 mm, so 10 cells = 1 mm).
        let windowed = WaveRequest {
            sources: vec![grid.cell_of(Point::new(mm(3.0), mm(3.0)), LayerId(0))],
            targets: vec![grid.cell_of(Point::new(mm(28.0), mm(17.0)), LayerId(0))],
            window: Some((20, 20, 290, 190)),
            ..goal.clone()
        };
        for (what, req) in [("full", &full), ("astar", &goal), ("window", &windowed)] {
            group.bench_function(format!("{name}/{what}"), |b| {
                let mut s = CpuSolver::default();
                b.iter(|| {
                    let field = s.solve_sync(black_box(&grid), black_box(req));
                    black_box(&field);
                    s.recycle(field);
                });
            });
        }
    }
    group.finish();
}

criterion_group!(benches, solver);
criterion_main!(benches);
