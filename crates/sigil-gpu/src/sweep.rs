//! Batched directional sweeps on the GPU (ADR-0002, `shaders/sweep.wgsl`): the exact
//! distance fields of many [`WindowProblem`]s in one go, equal to
//! [`WindowProblem::solve_sweep`] cell for cell.
//!
//! TODO(phase 1): buffers are created and uploaded per call, and whole fields are read
//! back; persistent buffers and a backtrace on the GPU come next (ADR-0002).

use bytemuck::{Pod, Zeroable};
use sigil_router::{INF, WindowProblem};
use wgpu::util::DeviceExt;

use crate::solver::GpuError;

/// Must match `WG` in `sweep.wgsl` (the via pass; rows and columns use a workgroup per line).
const WORKGROUP: u32 = 64;
/// Rounds (3 dispatches each) in the first submit — searches on the reference boards
/// need ~20 on average — and in each later one, before the host reads `changed`.
const FIRST_ROUNDS: u32 = 24;
const ROUNDS_PER_SUBMIT: u32 = 8;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    n_problems: u32,
    total_rows: u32,
    total_cols: u32,
    total_xys: u32,
    stride_rows: u32,
    stride_cols: u32,
    stride_xys: u32,
    _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Meta {
    off: u32,
    w: u32,
    h: u32,
    nl: u32,
    rows_start: u32,
    cols_start: u32,
    xys_start: u32,
    _pad: u32,
}

/// Counters of the batched GPU path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchStats {
    /// `solve_batch` calls and problems solved.
    pub batches: u64,
    pub problems: u64,
    /// Rounds run (in blocks of `ROUNDS_PER_SUBMIT`) and host round-trips.
    pub rounds: u64,
    pub submits: u64,
    /// Cells uploaded (over all problems).
    pub cells: u64,
}

pub(crate) struct SweepKernel {
    rows: wgpu::ComputePipeline,
    cols: wgpu::ComputePipeline,
    vias: wgpu::ComputePipeline,
}

impl SweepKernel {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::include_wgsl!("shaders/sweep.wgsl"));
        let pipeline = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Self {
            rows: pipeline("relax_rows"),
            cols: pipeline("relax_cols"),
            vias: pipeline("relax_vias"),
        }
    }

    pub(crate) async fn solve(
        &self,
        solver: &crate::GpuSolver,
        problems: &[WindowProblem],
        stats: &mut BatchStats,
    ) -> Result<Vec<Vec<u32>>, GpuError> {
        if problems.is_empty() {
            return Ok(Vec::new());
        }
        let dev = solver.device();
        let mut metas = Vec::with_capacity(problems.len());
        let (mut off, mut rows, mut cols, mut xys) = (0u32, 0u32, 0u32, 0u32);
        for p in problems {
            metas.push(Meta {
                off,
                w: p.w,
                h: p.h,
                nl: p.nl,
                rows_start: rows,
                cols_start: cols,
                xys_start: xys,
                _pad: 0,
            });
            off += p.len() as u32;
            rows += p.h * p.nl;
            cols += p.w * p.nl;
            xys += p.w * p.h;
        }
        let n = off as usize;
        let concat = |f: fn(&WindowProblem) -> &[u32]| -> Vec<u32> {
            problems.iter().flat_map(|p| f(p).iter().copied()).collect()
        };
        let (ch, cv, cz) = (concat(|p| &p.ch), concat(|p| &p.cv), concat(|p| &p.cz));
        let mut dist = vec![INF; n];
        // Lines through a source start dirty (see `sweep.wgsl`).
        let (mut row_dirty, mut col_dirty, mut xy_dirty) = (
            vec![0u32; rows as usize],
            vec![0u32; cols as usize],
            vec![0u32; xys as usize],
        );
        for (p, m) in problems.iter().zip(&metas) {
            for &s in &p.sources {
                dist[(m.off + s) as usize] = 0;
                let (l, r) = (s / (p.w * p.h), s % (p.w * p.h));
                let (y, x) = (r / p.w, r % p.w);
                row_dirty[(m.rows_start + l * p.h + y) as usize] = 1;
                col_dirty[(m.cols_start + l * p.w + x) as usize] = 1;
                xy_dirty[(m.xys_start + r) as usize] = 1;
            }
        }

        let max_dim = dev.limits().max_compute_workgroups_per_dimension;
        // `(groups x, groups y, stride)`: `per` work items per workgroup; the stride is in
        // workgroups when a workgroup is one item (a line), else in invocations.
        let fold = |items: u32, per: u32| {
            let groups = items.div_ceil(per).max(1);
            let wx = groups.min(max_dim);
            (
                wx,
                groups.div_ceil(wx),
                if per == 1 { wx } else { wx * per },
            )
        };
        let (gr, gc, gv) = (fold(rows, 1), fold(cols, 1), fold(xys, WORKGROUP));
        let params = Params {
            n_problems: problems.len() as u32,
            total_rows: rows,
            total_cols: cols,
            total_xys: xys,
            stride_rows: gr.2,
            stride_cols: gc.2,
            stride_xys: gv.2,
            _pad: 0,
        };

        let storage = |label, data: &[u8], extra| {
            dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: data,
                usage: wgpu::BufferUsages::STORAGE | extra,
            })
        };
        let none = wgpu::BufferUsages::empty();
        let params_buf = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("sweep params"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let meta_buf = storage("sweep metas", bytemuck::cast_slice(&metas), none);
        let ch_buf = storage("sweep ch", bytemuck::cast_slice(&ch), none);
        let cv_buf = storage("sweep cv", bytemuck::cast_slice(&cv), none);
        let cz_buf = storage("sweep cz", bytemuck::cast_slice(&cz), none);
        let dist_buf = storage(
            "sweep dist",
            bytemuck::cast_slice(&dist),
            wgpu::BufferUsages::COPY_SRC,
        );
        let row_dirty_buf = storage("sweep row dirty", bytemuck::cast_slice(&row_dirty), none);
        let col_dirty_buf = storage("sweep col dirty", bytemuck::cast_slice(&col_dirty), none);
        let xy_dirty_buf = storage("sweep xy dirty", bytemuck::cast_slice(&xy_dirty), none);
        let flag_buf = storage(
            "sweep changed",
            bytemuck::bytes_of(&0u32),
            wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
        );
        let readback = |label, size| {
            dev.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let flag_rb = readback("sweep changed readback", 4);
        let dist_rb = readback("sweep dist readback", n as u64 * 4);

        let bind = |pipeline: &wgpu::ComputePipeline| {
            let bufs = [
                &params_buf,
                &meta_buf,
                &ch_buf,
                &cv_buf,
                &cz_buf,
                &dist_buf,
                &flag_buf,
                &row_dirty_buf,
                &col_dirty_buf,
                &xy_dirty_buf,
            ];
            let entries: Vec<wgpu::BindGroupEntry> = bufs
                .iter()
                .enumerate()
                .map(|(i, b)| wgpu::BindGroupEntry {
                    binding: i as u32,
                    resource: b.as_entire_binding(),
                })
                .collect();
            dev.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sweep"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries,
            })
        };
        let passes = [
            (&self.rows, bind(&self.rows), gr),
            (&self.cols, bind(&self.cols), gc),
            (&self.vias, bind(&self.vias), gv),
        ];

        // A fixed point needs at most `n` rounds (every round finalises ≥ 1 cell).
        let mut rounds = 0u32;
        loop {
            solver
                .queue()
                .write_buffer(&flag_buf, 0, bytemuck::bytes_of(&0u32));
            let mut enc = dev.create_command_encoder(&Default::default());
            let block = if rounds == 0 {
                FIRST_ROUNDS
            } else {
                ROUNDS_PER_SUBMIT
            };
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                for _ in 0..block {
                    for (pipeline, bg, (wx, wy, _)) in &passes {
                        pass.set_pipeline(pipeline);
                        pass.set_bind_group(0, bg, &[]);
                        pass.dispatch_workgroups(*wx, *wy, 1);
                    }
                }
            }
            enc.copy_buffer_to_buffer(&flag_buf, 0, &flag_rb, 0, 4);
            solver.queue().submit([enc.finish()]);
            rounds += block;
            stats.submits += 1;
            let changed = solver.read_u32s(&flag_rb).await?[0];
            if changed == 0 || rounds as usize > n + ROUNDS_PER_SUBMIT as usize {
                break;
            }
        }

        let mut enc = dev.create_command_encoder(&Default::default());
        enc.copy_buffer_to_buffer(&dist_buf, 0, &dist_rb, 0, n as u64 * 4);
        solver.queue().submit([enc.finish()]);
        let all = solver.read_u32s(&dist_rb).await?;

        stats.batches += 1;
        stats.problems += problems.len() as u64;
        stats.rounds += rounds as u64;
        stats.cells += n as u64;
        Ok(problems
            .iter()
            .zip(&metas)
            .map(|(p, m)| all[m.off as usize..m.off as usize + p.len()].to_vec())
            .collect())
    }
}
