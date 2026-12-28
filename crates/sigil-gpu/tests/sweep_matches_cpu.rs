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

/// Goal-directed bounded sweeps on the GPU must match `WindowProblem::solve_sweep` cell
/// for cell, and pick the exact same target and backtrace as `CpuSolver`.
#[test]
fn bounded_gpu_sweep_equals_cpu_and_astar() {
    let Ok(mut gpu) = pollster::block_on(GpuSolver::new()) else {
        eprintln!("no GPU adapter — skipping");
        return;
    };
    let mut rnd = rng(0x7777_4242);
    let mut cases = Vec::new();
    let mut problems = Vec::new();

    for case in 0..64u32 {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(7.2), mm(5.4)));
        let nl = 1 + case % 4;
        let mut grid = RoutingGrid::new(area, mm(0.1), nl).unwrap();
        for c in grid.cost.iter_mut() {
            *c = match rnd() % 11 {
                0 => u32::MAX,
                1 => 1_000_000,
                2..=4 => 10 + rnd() % 40,
                _ => 10,
            };
        }
        for v in grid.via_penalty.iter_mut() {
            *v = match rnd() % 8 {
                0 => INF,
                1 => 200,
                _ => 0,
            };
        }
        for e in grid.dir_extra.iter_mut() {
            *e = [0, 5, 15, u32::MAX][(rnd() % 4) as usize];
        }
        grid.diagonal = case % 3 == 1;
        grid.diag_extra
            .iter_mut()
            .for_each(|e| *e = [0, 4, 11, u32::MAX][(rnd() % 4) as usize]);
        let window = (case % 4 != 0).then(|| {
            let (a, b) = (rnd() % grid.nx, rnd() % grid.nx);
            let (c, d) = (rnd() % grid.ny, rnd() % grid.ny);
            (a.min(b), c.min(d), a.max(b), c.max(d))
        });
        // Mix bounded requests (1..40 targets, incl. source==target and all-outside-window)
        // with occasional unbounded requests in the same batch.
        let bounded = case % 9 != 0;
        let n_targets = if bounded {
            1 + (rnd() % 40) as usize
        } else {
            0
        };
        let req = WaveRequest {
            net: 0,
            sources: (0..1 + rnd() % 4)
                .map(|_| rnd() % grid.len() as u32)
                .collect(),
            via_cost: 20 + rnd() % 300,
            targets: (0..n_targets).map(|_| rnd() % grid.len() as u32).collect(),
            min_step: if bounded { 10 } else { 0 },
            window,
        };
        problems.push(WindowProblem::extract(&grid, &req));
        cases.push((grid, req));
    }

    let got = pollster::block_on(gpu.solve_batch(&problems)).unwrap();
    for (i, ((grid, req), (p, g))) in cases.iter().zip(problems.iter().zip(&got)).enumerate() {
        let (want, rounds) = p.solve_sweep();
        let diffs = want.iter().zip(g).filter(|(a, b)| a != b).count();
        assert_eq!(
            diffs, 0,
            "bounded problem {i} ({}×{}×{}, {rounds} rounds) differs in {diffs} cells",
            p.w, p.h, p.nl
        );
        if !req.targets.is_empty() {
            let cpu = sigil_router::CpuSolver::default().solve_sync(grid, req);
            let dist_of = |c: u32| p.local(c).map_or(INF, |idx| g[idx as usize]);
            let best_cpu = *req
                .targets
                .iter()
                .min_by_key(|&&c| (cpu.dist[c as usize], c))
                .unwrap();
            let best_gpu = *req
                .targets
                .iter()
                .min_by_key(|&&c| (dist_of(c), c))
                .unwrap();
            assert_eq!(
                (dist_of(best_gpu), best_gpu),
                (cpu.dist[best_cpu as usize], best_cpu),
                "target choice mismatch on problem {i}"
            );
            if cpu.dist[best_cpu as usize] != INF {
                assert_eq!(
                    p.backtrace(g, p.local(best_gpu).unwrap()),
                    sigil_router::engine::backtrace(grid, req, &cpu, best_cpu),
                    "backtrace mismatch on problem {i}"
                );
            }
        }
    }
    eprintln!("bounded GPU sweep: {:?}", gpu.batch_stats);
}

/// `solve_grid_paths` (GPU base-grid + sparse delta materialisation, VRAM slot reuse,
/// and GPU-side target selection + backtrace) must match `CpuSolver` path for path.
#[test]
fn gpu_grid_paths_with_deltas_and_slot_reuse_equal_cpu() {
    use sigil_router::{CellDelta, CpuSolver, GridProblem, next_grid_epoch};

    let Ok(mut gpu) = pollster::block_on(GpuSolver::new()) else {
        eprintln!("no GPU adapter — skipping");
        return;
    };
    let mut rnd = rng(0x3141_5926);

    for diag in [false, true] {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(6.4), mm(4.8)));
        let mut base = RoutingGrid::new(area, mm(0.1), 3).unwrap();
        for c in base.cost.iter_mut() {
            *c = match rnd() % 11 {
                0 => u32::MAX,
                1 => 1_000_000,
                2..=4 => 10 + rnd() % 40,
                _ => 10,
            };
        }
        for v in base.via_penalty.iter_mut() {
            *v = match rnd() % 8 {
                0 => INF,
                1 => 180,
                _ => 0,
            };
        }
        for o in base.owner.iter_mut() {
            if rnd().is_multiple_of(20) {
                *o = rnd() % 6;
            }
        }
        base.dir_extra = vec![0, 5, u32::MAX, u32::MAX, 5, 0];
        base.diagonal = diag;
        base.diag_extra = vec![0, u32::MAX, 4];

        let epochs = (next_grid_epoch(), next_grid_epoch());
        // Prepare 8 slots with distinct nets, windows and sparse deltas, then run 3
        // rounds: round 0 materialises all 8; rounds 1–2 reuse a subset of slots and
        // replace others (`reuse_cost = false`) while changing sources and targets.
        type SlotCfg = (u32, Option<sigil_router::solver::CellBox>, Vec<CellDelta>);
        let mut slot_cfg: Vec<SlotCfg> = (0..8u32)
            .map(|s| {
                let net = s % 6;
                let win = (s % 3 != 0).then(|| {
                    let (a, b) = (rnd() % base.nx, rnd() % base.nx);
                    let (c, d) = (rnd() % base.ny, rnd() % base.ny);
                    (a.min(b), c.min(d), a.max(b), c.max(d))
                });
                let mut seen = std::collections::HashSet::new();
                let mut deltas = Vec::new();
                for _ in 0..40 {
                    let cell = rnd() % base.len() as u32;
                    if seen.insert(cell) {
                        let cost = if rnd().is_multiple_of(7) {
                            u32::MAX
                        } else {
                            10 + rnd() % 30
                        };
                        let vp = if rnd().is_multiple_of(6) { INF } else { 0 };
                        deltas.push(CellDelta {
                            cell,
                            cost,
                            via_penalty: vp,
                        });
                    }
                }
                (net, win, deltas)
            })
            .collect();

        // Also track growing source lists on even unwindowed slots to test Voronoi
        // distance-field continuation (`full_field` + `added_from > 0`).
        let mut slot_sources: Vec<Vec<u32>> = (0..8u32)
            .map(|_| {
                (0..2 + rnd() % 3)
                    .map(|_| rnd() % base.len() as u32)
                    .collect()
            })
            .collect();

        for round in 0..3u32 {
            let active: Vec<u32> = (0..8u32)
                .filter(|&s| round == 0 || (s + round) % 2 == 0)
                .collect();
            let mut probs = Vec::new();
            for &s in &active {
                let mut reuse_cost = round > 0;
                if round == 2 && s == 2 {
                    // Replace slot 2 mid-epoch with fresh deltas (`reuse_cost = false`).
                    slot_cfg[s as usize].2.push(CellDelta {
                        cell: rnd() % base.len() as u32,
                        cost: 15,
                        via_penalty: 0,
                    });
                    reuse_cost = false;
                }
                let (net, window, ref deltas) = slot_cfg[s as usize];
                let cont = window.is_none();
                let added_from = if reuse_cost && cont {
                    let prev_len = slot_sources[s as usize].len();
                    for _ in 0..1 + rnd() % 3 {
                        slot_sources[s as usize].push(rnd() % base.len() as u32);
                    }
                    prev_len
                } else {
                    slot_sources[s as usize] = (0..2 + rnd() % 4)
                        .map(|_| rnd() % base.len() as u32)
                        .collect();
                    0
                };
                probs.push(GridProblem {
                    slot: s,
                    reuse_cost,
                    full_field: cont && round < 2,
                    added_from,
                    net,
                    via_cost: 30 + (s * 15),
                    min_step: 10,
                    window,
                    deltas: deltas.clone(),
                    sources: slot_sources[s as usize].clone(),
                    targets: (0..1 + rnd() % 20)
                        .map(|_| rnd() % base.len() as u32)
                        .collect(),
                });
            }

            let got = pollster::block_on(gpu.solve_grid_paths(&base, epochs, &probs)).unwrap();
            for (idx, p) in probs.iter().enumerate() {
                let mut mod_grid = base.clone();
                for d in &p.deltas {
                    mod_grid.cost[d.cell as usize] = d.cost;
                    mod_grid.via_penalty[d.cell as usize] = d.via_penalty;
                }
                let req = WaveRequest {
                    net: p.net,
                    sources: p.sources.clone(),
                    via_cost: p.via_cost,
                    targets: p.targets.clone(),
                    min_step: p.min_step,
                    window: p.window,
                };
                let cpu = CpuSolver::default().solve_sync(&mod_grid, &req);
                let best_cpu = p
                    .targets
                    .iter()
                    .copied()
                    .min_by_key(|&c| (cpu.dist[c as usize], c))
                    .filter(|&c| cpu.dist[c as usize] != INF)
                    .map(|c| (c, sigil_router::engine::backtrace(&mod_grid, &req, &cpu, c)));
                assert_eq!(
                    got[idx], best_cpu,
                    "diag={diag} round={round} slot={} mismatch",
                    p.slot
                );
            }
        }
    }
    eprintln!("grid paths GPU stats: {:?}", gpu.batch_stats);
}

/// In-kernel exact `f`-cap (`Meta.cap`) + selective `cap = INF` retry must match
/// full-grid `CpuSolver` path for path, including detours exceeding the cap, ties,
/// multi-pin trees, unreachable targets, and diagonal steps.
#[test]
fn gpu_f_cap_matches_cpu_exact() {
    use sigil_router::{CellDelta, CpuSolver, GridProblem, next_grid_epoch};

    let Ok(mut gpu) = pollster::block_on(GpuSolver::new()) else {
        eprintln!("no GPU adapter — skipping");
        return;
    };
    let mut rnd = rng(0xCAFE_BEEF);

    for diag in [false, true] {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(18.0), mm(14.0)));
        let nl = if diag { 2 } else { 3 };
        let mut base = RoutingGrid::new(area, mm(0.1), nl).unwrap();
        for c in base.cost.iter_mut() {
            *c = match rnd() % 18 {
                0 => u32::MAX,
                1 => 200,
                2..=4 => 10 + rnd() % 30,
                _ => 10,
            };
        }
        for v in base.via_penalty.iter_mut() {
            *v = match rnd() % 12 {
                0 => INF,
                1 => 150,
                _ => 0,
            };
        }
        for l in 0..nl as usize {
            base.dir_extra[2 * l] = if l % 2 == 0 { 0 } else { 5 };
            base.dir_extra[2 * l + 1] = if l % 2 == 0 { 5 } else { 0 };
        }
        base.diagonal = diag;
        if diag {
            base.diag_extra.fill(0);
        }
        // Long barrier wall to force detours well above `initial_cap` (triggers retries!).
        for y in 20..120 {
            for l in 0..nl {
                let c = base.idx(90, y, l);
                base.cost[c as usize] = u32::MAX;
            }
        }
        // Boxed-in unreachable corner.
        for x in 10..20 {
            for l in 0..nl {
                let a = base.idx(x, 10, l);
                let b = base.idx(x, 20, l);
                base.cost[a as usize] = u32::MAX;
                base.cost[b as usize] = u32::MAX;
            }
        }
        for y in 10..=20 {
            for l in 0..nl {
                let a = base.idx(10, y, l);
                let b = base.idx(19, y, l);
                base.cost[a as usize] = u32::MAX;
                base.cost[b as usize] = u32::MAX;
            }
        }

        let epochs = (next_grid_epoch(), next_grid_epoch());
        let mut probs = Vec::new();
        for i in 0..64u32 {
            let (sources, targets) = match i % 4 {
                0 => (
                    vec![base.idx(75, 70, 0)],
                    vec![base.idx(105, 70, 0)], // Forces detour around y=20..120 wall.
                ),
                1 => (
                    vec![base.idx(15, 15, 0)], // Boxed-in unreachable.
                    vec![base.idx(50, 50, 0)],
                ),
                2 => {
                    let sx = 30 + rnd() % 40;
                    let sy = 30 + rnd() % 60;
                    (
                        vec![
                            base.idx(sx, sy, rnd() % nl),
                            base.idx(sx + 5, sy + 3, rnd() % nl),
                        ],
                        vec![
                            base.idx(sx + 15 + rnd() % 15, sy + rnd() % 20, rnd() % nl),
                            base.idx(sx + rnd() % 15, sy + 15 + rnd() % 15, rnd() % nl),
                        ],
                    )
                }
                _ => (
                    vec![base.idx(120 + rnd() % 40, 40 + rnd() % 50, rnd() % nl)],
                    (0..3)
                        .map(|_| base.idx(110 + rnd() % 60, 20 + rnd() % 90, rnd() % nl))
                        .collect(),
                ),
            };
            let deltas = if i % 5 == 0 {
                vec![CellDelta {
                    cell: sources[0],
                    cost: 10,
                    via_penalty: 0,
                }]
            } else {
                Vec::new()
            };
            probs.push(GridProblem {
                slot: i % 8,
                reuse_cost: false,
                full_field: false,
                added_from: 0,
                net: i % 4,
                via_cost: 30 + (i % 3) * 150,
                min_step: 10,
                window: None,
                deltas,
                sources,
                targets,
            });
        }

        for chunk in probs.chunks(8) {
            let got = pollster::block_on(gpu.solve_grid_paths(&base, epochs, chunk)).unwrap();
            for (idx, p) in chunk.iter().enumerate() {
                let mut mod_grid = base.clone();
                for d in &p.deltas {
                    mod_grid.cost[d.cell as usize] = d.cost;
                    mod_grid.via_penalty[d.cell as usize] = d.via_penalty;
                }
                let req = WaveRequest {
                    net: p.net,
                    sources: p.sources.clone(),
                    via_cost: p.via_cost,
                    targets: p.targets.clone(),
                    min_step: p.min_step,
                    window: None,
                };
                let cpu = CpuSolver::default().solve_sync(&mod_grid, &req);
                let best_cpu = p
                    .targets
                    .iter()
                    .copied()
                    .min_by_key(|&c| (cpu.dist[c as usize], c))
                    .filter(|&c| cpu.dist[c as usize] != INF)
                    .map(|c| (c, sigil_router::engine::backtrace(&mod_grid, &req, &cpu, c)));
                assert_eq!(
                    got[idx], best_cpu,
                    "f-cap diag={diag} slot={} idx={idx} mismatch",
                    p.slot
                );
            }
        }
    }
    eprintln!("f-cap GPU stats: {:?}", gpu.batch_stats);
    assert!(gpu.batch_stats.cap_used > 0, "f-cap never fired");
    assert!(gpu.batch_stats.cap_retries > 0, "f-cap retry never fired");
}
