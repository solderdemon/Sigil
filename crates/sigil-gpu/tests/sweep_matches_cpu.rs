//! The batched GPU sweep must produce exactly the CPU reference field of every problem
//! (`WindowProblem::solve_sweep`). Skips (passes) when the machine has no GPU adapter.

use sigil_core::{LayerId, Point, Rect, mm};
use sigil_gpu::GpuSolver;
use sigil_router::{INF, RoutingGrid, WaveRequest, WavefrontSolver, WindowProblem};

fn rng(mut seed: u32) -> impl FnMut() -> u32 {
    move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    }
}

#[test]
fn batched_gpu_sweep_equals_cpu() {
    let Ok(mut gpu) = pollster::block_on(GpuSolver::new()) else {
        eprintln!("no GPU adapter — skipping");
        return;
    };
    let mut rnd = rng(0xfeed_beef);
    let mut problems = Vec::new();

    // Random grids: 1–4 layers, walls, expensive cells, via bans, saturating costs,
    // preferred directions, windows (some with no source inside).
    for case in 0..24u32 {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(6.0), mm(4.5)));
        let mut grid = RoutingGrid::new(area, mm(0.1), 1 + case % 4).unwrap();
        for c in grid.cost.iter_mut() {
            *c = match rnd() % 12 {
                0 => u32::MAX,
                1 => 1_000_000,
                2 | 3 => 20 + rnd() % 40,
                _ => 10,
            };
        }
        for v in grid.via_penalty.iter_mut() {
            *v = match rnd() % 9 {
                0 => INF,
                1 => INF - 3,
                2 => 250,
                _ => 0,
            };
        }
        for e in grid.dir_extra.iter_mut() {
            *e = [0, 5, 15, u32::MAX][(rnd() % 4) as usize];
        }
        grid.owner.iter_mut().for_each(|o| {
            if rnd().is_multiple_of(30) {
                *o = 9;
            }
        });
        let window = (case % 3 != 0).then(|| {
            let (a, b) = (rnd() % grid.nx, rnd() % grid.nx);
            let (c, d) = (rnd() % grid.ny, rnd() % grid.ny);
            (a.min(b), c.min(d), a.max(b), c.max(d))
        });
        let req = WaveRequest {
            net: case % 11,
            sources: (0..1 + rnd() % 4)
                .map(|_| rnd() % grid.len() as u32)
                .collect(),
            via_cost: 20 + rnd() % 400,
            targets: vec![],
            min_step: 0,
            window,
        };
        problems.push(WindowProblem::extract(&grid, &req));
    }

    // A serpentine on one layer: the path turns ~40 times, so it needs many more rounds
    // than one submit block.
    let area = Rect::new(Point::new(0, 0), Point::new(mm(8.0), mm(8.0)));
    let mut maze = RoutingGrid::new(area, mm(0.1), 1).unwrap();
    maze.cost.iter_mut().for_each(|c| *c = 10);
    for k in 0..39u32 {
        let y = 2 * k + 1;
        let gap = if k % 2 == 0 { maze.nx - 1 } else { 0 };
        for x in (0..maze.nx).filter(|&x| x != gap) {
            let c = maze.idx(x, y, 0) as usize;
            maze.cost[c] = u32::MAX;
        }
    }
    let req = WaveRequest {
        net: 0,
        sources: vec![maze.cell_of(Point::new(mm(0.05), mm(0.05)), LayerId(0))],
        via_cost: 10,
        targets: vec![],
        min_step: 0,
        window: None,
    };
    problems.push(WindowProblem::extract(&maze, &req));

    // Long lines (600 cells, more than one 256-cell scan tile) both ways, with walls and
    // expensive stretches, and a window that cuts a tile boundary.
    for (case, (w, h)) in [(60.0, 2.0), (2.0, 60.0), (60.0, 2.0)]
        .into_iter()
        .enumerate()
    {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(w), mm(h)));
        let mut grid = RoutingGrid::new(area, mm(0.1), 2).unwrap();
        for c in grid.cost.iter_mut() {
            *c = match rnd() % 40 {
                0 => u32::MAX,
                1 => 1_000_000,
                2..=5 => 20 + rnd() % 40,
                _ => 10,
            };
        }
        grid.dir_extra = vec![0, 5, 5, 0];
        let req = WaveRequest {
            net: 0,
            sources: (0..3).map(|_| rnd() % grid.len() as u32).collect(),
            via_cost: 50,
            targets: vec![],
            min_step: 0,
            window: (case == 2).then_some((3, 0, 517, grid.ny - 1)),
        };
        problems.push(WindowProblem::extract(&grid, &req));
    }

    let got = pollster::block_on(gpu.solve_batch(&problems)).unwrap();
    assert_eq!(got.len(), problems.len());
    for (i, (p, g)) in problems.iter().zip(&got).enumerate() {
        let (want, rounds) = p.solve_sweep();
        let diffs = want.iter().zip(g).filter(|(a, b)| a != b).count();
        assert_eq!(
            diffs, 0,
            "problem {i} ({}×{}×{}, {rounds} CPU rounds)",
            p.w, p.h, p.nl
        );
    }
    let maze_rounds = problems[problems.len() - 4].solve_sweep().1;
    assert!(
        maze_rounds > 16,
        "the maze should need several submits ({maze_rounds})"
    );
    assert!(gpu.batch_stats.submits > 2, "{:?}", gpu.batch_stats);

    // The device buffers persist: a smaller, reordered batch after a big one must not
    // see anything the previous call left behind, and must not reallocate.
    let again: Vec<WindowProblem> = problems.iter().rev().step_by(3).cloned().collect();
    let got = pollster::block_on(gpu.solve_batch(&again)).unwrap();
    for (i, (p, g)) in again.iter().zip(&got).enumerate() {
        assert_eq!(&p.solve_sweep().0, g, "second call, problem {i}");
    }
    assert_eq!(gpu.batch_stats.reallocs, 1, "{:?}", gpu.batch_stats);
    eprintln!("batched sweep: {:?}", gpu.batch_stats);
}

/// 45° steps in both `sweep.wgsl` (batched, including mixed diagonal/orthogonal batches)
/// and `wavefront.wgsl` must match the CPU reference cell for cell.
#[test]
fn gpu_diagonal_steps_equal_cpu() {
    let Ok(mut gpu) = pollster::block_on(GpuSolver::new()) else {
        eprintln!("no GPU adapter — skipping");
        return;
    };
    let area = Rect::new(Point::new(0, 0), Point::new(mm(8.0), mm(6.0)));
    let mut grid = RoutingGrid::new(area, mm(0.1), 3).unwrap();
    // Diagonal wall with 1-cell gaps to exercise no-corner-cutting.
    for k in 10..45 {
        grid.block_rect(
            Rect::new(
                Point::new(mm(k as f64 * 0.1), mm(k as f64 * 0.1)),
                Point::new(mm(k as f64 * 0.1 + 0.05), mm(k as f64 * 0.1 + 0.05)),
            ),
            LayerId(0),
        );
    }
    for i in (0..grid.len()).step_by(7) {
        if grid.cost[i] != u32::MAX {
            grid.cost[i] = 13;
        }
    }
    grid.dir_extra = vec![0, 7, 7, 0, 3, 3];
    grid.diagonal = true;
    grid.diag_extra = vec![0, 5, 11];

    let req_full = WaveRequest {
        net: 0,
        sources: vec![grid.cell_of(Point::new(mm(0.5), mm(0.5)), LayerId(0))],
        via_cost: 20,
        targets: vec![],
        min_step: 0,
        window: None,
    };
    let req_win = WaveRequest {
        sources: vec![
            grid.cell_of(Point::new(mm(2.0), mm(1.5)), LayerId(0)),
            grid.cell_of(Point::new(mm(5.0), mm(4.0)), LayerId(1)),
        ],
        window: Some((10, 5, 65, 50)),
        ..req_full.clone()
    };

    // Mixed batch: diagonal, orthogonal, diagonal.
    let mut ortho_grid = grid.clone();
    ortho_grid.diagonal = false;
    let problems = vec![
        WindowProblem::extract(&grid, &req_full),
        WindowProblem::extract(&ortho_grid, &req_win),
        WindowProblem::extract(&grid, &req_win),
    ];
    let got = pollster::block_on(gpu.solve_batch(&problems)).unwrap();
    for (i, (p, g)) in problems.iter().zip(&got).enumerate() {
        let (want, _) = p.solve_sweep();
        let diffs = want.iter().zip(g).filter(|(a, b)| a != b).count();
        assert_eq!(diffs, 0, "diagonal sweep batch problem {i} differs");
    }

    // Also verify non-batched wavefront.wgsl against CPU solver.
    gpu.batched = false;
    let cpu = sigil_router::CpuSolver::default().solve_sync(&grid, &req_full);
    let wf = pollster::block_on(gpu.solve(&grid, &req_full)).unwrap();
    assert_eq!(
        wf.dist, cpu.dist,
        "wavefront.wgsl diagonal field differs from CPU"
    );
}

/// No direction states in the WGSL kernels: a bend cost must be refused (ADR-0004).
#[test]
fn gpu_refuses_bend_cost() {
    let Ok(mut gpu) = pollster::block_on(GpuSolver::new()) else {
        eprintln!("no GPU adapter — skipping");
        return;
    };
    let area = Rect::new(Point::new(0, 0), Point::new(mm(2.0), mm(2.0)));
    let mut grid = RoutingGrid::new(area, mm(0.1), 2).unwrap();
    grid.bend_cost = 10;
    let req = WaveRequest {
        net: 0,
        sources: vec![0],
        via_cost: 10,
        targets: vec![],
        min_step: 0,
        window: None,
    };
    let problem = WindowProblem::extract(&grid, &req);
    assert!(pollster::block_on(gpu.solve_batch(&[problem])).is_err());
    gpu.batched = false;
    assert!(pollster::block_on(gpu.solve(&grid, &req)).is_err());
}
