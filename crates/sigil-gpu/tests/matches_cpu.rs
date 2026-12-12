//! The GPU solver must produce exactly the CPU reference distance field.
//! Skips (passes) when the machine has no GPU adapter, e.g. headless CI.

use sigil_core::{LayerId, Point, Rect, mm};
use sigil_gpu::GpuSolver;
use sigil_router::{CpuSolver, RoutingGrid, WaveRequest, WavefrontSolver};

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
    let req = WaveRequest {
        net: 0,
        sources: vec![grid.cell_of(Point::new(mm(1.0), mm(1.0)), LayerId(0))],
        via_cost: 10,
    };

    let cpu = CpuSolver.solve_sync(&grid, &req);
    let got = pollster::block_on(gpu.solve(&grid, &req)).unwrap();
    assert_eq!(got, cpu, "GPU and CPU distance fields differ");
}
