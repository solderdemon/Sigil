//! The GPU solver must produce exactly the CPU reference distance field.
//! Skips (passes) when the machine has no GPU adapter, e.g. headless CI.

use sigil_core::{LayerId, Point, Rect, mm};
use sigil_gpu::GpuSolver;
use sigil_router::{
    CpuSolver, RoutingGrid, WaveRequest, WavefrontSolver,
    solver::{neighbours, step_cost},
};

#[test]
fn gpu_distance_field_equals_cpu() {
    let Ok(mut gpu) = pollster::block_on(GpuSolver::new()) else {
        eprintln!("no GPU adapter — skipping");
        return;
    };

    let area = Rect::new(Point::new(0, 0), Point::new(mm(30.0), mm(20.0)));
    let mut grid = RoutingGrid::new(area, mm(0.1), 4).unwrap();
    // A wall with a gap on layer 0, fully closed on layer 1, plus some expensive cells.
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
    // Saturation path: a huge penalty must behave like "no via here" on both sides.
    for i in (0..grid.len()).step_by(11) {
        grid.via_penalty[i] = u32::MAX - 2;
    }
    // Preferred directions: layer 0 horizontal, layer 1 vertical, layer 3 saturating.
    grid.dir_extra = vec![0, 15, 15, 0, 0, 0, u32::MAX, 7];
    // Exactly INF is the router's "via banned here" (pad keep-outs).
    for i in (0..grid.len()).step_by(13) {
        grid.via_penalty[i] = u32::MAX;
    }
    let full = WaveRequest {
        net: 0,
        sources: vec![grid.cell_of(Point::new(mm(1.0), mm(1.0)), LayerId(0))],
        via_cost: 10,
        targets: vec![],
        min_step: 0,
        window: None,
    };
    // A window (ADR-0002) cutting through the wall's gap, with one source outside it.
    let windowed = WaveRequest {
        sources: vec![
            grid.cell_of(Point::new(mm(1.0), mm(1.0)), LayerId(0)),
            grid.cell_of(Point::new(mm(8.0), mm(12.0)), LayerId(1)),
        ],
        window: Some((40, 30, 220, 195)),
        ..full.clone()
    };
    for req in [full.clone(), windowed.clone()] {
        check(&mut gpu, &grid, &req);
    }

    // 45° steps (8-neighbour + no corner cutting + per-layer diag_extra).
    let mut diag_grid = grid.clone();
    diag_grid.diagonal = true;
    diag_grid.diag_extra = vec![0, 5, 12, u32::MAX];
    for req in [full, windowed] {
        check(&mut gpu, &diag_grid, &req);
    }
}

fn check(gpu: &mut GpuSolver, grid: &RoutingGrid, req: &WaveRequest) {
    let grid = grid.clone();
    let req = req.clone();
    let cpu = CpuSolver::default().solve_sync(&grid, &req);
    let got = pollster::block_on(gpu.solve(&grid, &req)).unwrap();
    let diffs: Vec<usize> = (0..grid.len())
        .filter(|&i| got.dist[i] != cpu.dist[i])
        .collect();
    if let Some(&i) = diffs.first() {
        // Which side is wrong? A correct field satisfies the Bellman equation everywhere.
        for (name, f) in [("gpu", &got), ("cpu", &cpu)] {
            let bad: Vec<_> = (0..grid.len() as u32)
                .filter(|&c| {
                    grid.passable(c, 0) && req.in_window(&grid, c) && f.dist[c as usize] != 0
                })
                .filter(|&c| {
                    let best = neighbours(&grid, c)
                        .filter(|&(n, _)| f.dist[n as usize] != u32::MAX)
                        .filter_map(|(n, step)| {
                            step_cost(&grid, &req, n, c, step)
                                .map(|s| f.dist[n as usize].saturating_add(s))
                        })
                        .min()
                        .unwrap_or(u32::MAX);
                    best != f.dist[c as usize]
                })
                .take(3)
                .map(|c| (grid.coords(c), f.dist[c as usize]))
                .collect();
            eprintln!("{name}: Bellman-inconsistent cells {bad:?}");
        }
        let (x, y, l) = grid.coords(i as u32);
        panic!(
            "{} cells differ; first at {i} ({x},{y},L{l}): gpu {} cpu {} cost {} via_penalty {}",
            diffs.len(),
            got.dist[i],
            cpu.dist[i],
            grid.cost[i],
            grid.via_penalty[i]
        );
    }
}
