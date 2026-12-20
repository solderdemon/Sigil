//! Batched directional sweeps on the GPU (ADR-0002, `shaders/sweep.wgsl`): the exact
//! distance fields of many [`WindowProblem`]s in one go, equal to
//! [`WindowProblem::solve_sweep`] cell for cell.
//!
//! Device buffers persist across calls and only grow; a call uploads each problem's cell
//! costs and via penalties straight into them (no intermediate copy), and distances and
//! dirty flags are initialised on the GPU from a list of sources.
//! TODO(phase 1): whole fields are still read back; a backtrace on the GPU would read
//! back paths only (ADR-0002).

use bytemuck::{Pod, Zeroable};
use sigil_router::WindowProblem;

use crate::solver::GpuError;

/// Must match `WG` in `sweep.wgsl` (stacks, init, seed; rows and columns use a workgroup
/// per line).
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
    total_cells: u32,
    n_sources: u32,
    stride_cells: u32,
    total_diags: u32,
    stride_diags: u32,
    _pad: [u32; 3],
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
    via_cost: u32,
    extra_start: u32,
    diags_start: u32,
    diagonal: u32,
    _pad0: u32,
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
    /// Times the persistent buffers had to grow.
    pub reallocs: u64,
}

/// Element counts a set of buffers holds.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Sizes {
    cells: u32,
    /// Work items: rows + columns + stacks.
    items: u32,
    problems: u32,
    extras: u32,
    sources: u32,
}

impl Sizes {
    fn fits(&self, need: &Sizes) -> bool {
        self.cells >= need.cells
            && self.items >= need.items
            && self.problems >= need.problems
            && self.extras >= need.extras
            && self.sources >= need.sources
    }

    /// `need`, rounded up to powers of two (and at least this), so growth is rare.
    fn grown(&self, need: &Sizes) -> Sizes {
        let g = |a: u32, b: u32| a.max(b).max(16).next_power_of_two();
        Sizes {
            cells: g(self.cells, need.cells),
            items: g(self.items, need.items),
            problems: g(self.problems, need.problems),
            extras: g(self.extras, need.extras),
            sources: g(self.sources, need.sources),
        }
    }
}

/// The persistent device buffers and the bind groups over them.
struct Buffers {
    size: Sizes,
    params: wgpu::Buffer,
    metas: wgpu::Buffer,
    cost: wgpu::Buffer,
    via_penalty: wgpu::Buffer,
    extras: wgpu::Buffer,
    dist: wgpu::Buffer,
    changed: wgpu::Buffer,
    /// Dirty flags: rows, then columns, then stacks.
    dirty: wgpu::Buffer,
    sources: wgpu::Buffer,
    changed_rb: wgpu::Buffer,
    dist_rb: wgpu::Buffer,
    /// Over all of the above, for every pipeline (they share one layout).
    group: wgpu::BindGroup,
}

pub(crate) struct SweepKernel {
    rows: wgpu::ComputePipeline,
    cols: wgpu::ComputePipeline,
    diag1: wgpu::ComputePipeline,
    diag2: wgpu::ComputePipeline,
    vias: wgpu::ComputePipeline,
    init: wgpu::ComputePipeline,
    seed: wgpu::ComputePipeline,
    /// Shared by every pipeline: all bindings of `sweep.wgsl`, whichever an entry point uses.
    layout: wgpu::BindGroupLayout,
    buffers: Option<Buffers>,
}

impl SweepKernel {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::include_wgsl!("shaders/sweep.wgsl"));
        // Bindings 0: params (uniform); 1–4 and 8: read-only storage; 5–7: read-write.
        // Eight storage buffers: the WebGPU default limit per shader stage.
        let entries: Vec<wgpu::BindGroupLayoutEntry> = (0..9u32)
            .map(|i| wgpu::BindGroupLayoutEntry {
                binding: i,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: match i {
                        0 => wgpu::BufferBindingType::Uniform,
                        5..=7 => wgpu::BufferBindingType::Storage { read_only: false },
                        _ => wgpu::BufferBindingType::Storage { read_only: true },
                    },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            })
            .collect();
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sweep"),
            entries: &entries,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sweep"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Self {
            rows: pipeline("relax_rows"),
            cols: pipeline("relax_cols"),
            diag1: pipeline("relax_diag1"),
            diag2: pipeline("relax_diag2"),
            vias: pipeline("relax_vias"),
            init: pipeline("init"),
            seed: pipeline("seed"),
            layout,
            buffers: None,
        }
    }

    fn allocate(&self, dev: &wgpu::Device, size: Sizes) -> Buffers {
        use wgpu::BufferUsages as U;
        let buf = |label, elems: u32, elem: u64, usage| {
            dev.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: elems as u64 * elem,
                usage,
                mapped_at_creation: false,
            })
        };
        let st = U::STORAGE | U::COPY_DST;
        let meta = std::mem::size_of::<Meta>() as u64;
        let params = buf(
            "sweep params",
            1,
            std::mem::size_of::<Params>() as u64,
            U::UNIFORM | U::COPY_DST,
        );
        let metas = buf("sweep metas", size.problems, meta, st);
        let cost = buf("sweep cost", size.cells, 4, st);
        let via_penalty = buf("sweep via penalty", size.cells, 4, st);
        let extras = buf("sweep extras", size.extras, 16, st);
        let dist = buf("sweep dist", size.cells, 4, U::STORAGE | U::COPY_SRC);
        let changed = buf("sweep changed", 1, 4, st | U::COPY_SRC);
        let dirty = buf("sweep dirty", size.items, 4, st);
        let sources = buf("sweep sources", size.sources, 16, st);
        let changed_rb = buf("sweep changed readback", 1, 4, U::MAP_READ | U::COPY_DST);
        let dist_rb = buf(
            "sweep dist readback",
            size.cells,
            4,
            U::MAP_READ | U::COPY_DST,
        );
        let all = [
            &params,
            &metas,
            &cost,
            &via_penalty,
            &extras,
            &dist,
            &changed,
            &dirty,
            &sources,
        ];
        let entries: Vec<wgpu::BindGroupEntry> = all
            .iter()
            .enumerate()
            .map(|(i, b)| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: b.as_entire_binding(),
            })
            .collect();
        let group = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sweep"),
            layout: &self.layout,
            entries: &entries,
        });
        Buffers {
            size,
            params,
            metas,
            cost,
            via_penalty,
            extras,
            dist,
            changed,
            dirty,
            sources,
            changed_rb,
            dist_rb,
            group,
        }
    }

    pub(crate) async fn solve(
        &mut self,
        dev: &wgpu::Device,
        queue: &wgpu::Queue,
        problems: &[WindowProblem],
        stats: &mut BatchStats,
    ) -> Result<Vec<Vec<u32>>, GpuError> {
        if problems.is_empty() {
            return Ok(Vec::new());
        }
        let mut metas = Vec::with_capacity(problems.len());
        let mut extras: Vec<[u32; 4]> = Vec::new();
        let mut sources: Vec<[u32; 4]> = Vec::new();
        let (mut off, mut rows, mut cols, mut xys, mut diags) = (0u32, 0u32, 0u32, 0u32, 0u32);
        for (prob_idx, p) in problems.iter().enumerate() {
            let m = Meta {
                off,
                w: p.w,
                h: p.h,
                nl: p.nl,
                rows_start: rows,
                cols_start: cols,
                xys_start: xys,
                via_cost: p.via_cost,
                extra_start: extras.len() as u32,
                diags_start: diags,
                diagonal: u32::from(p.diagonal),
                _pad0: 0,
            };
            for l in 0..p.nl as usize {
                let [hx, vx] = p.dir_extra[l];
                let dx = p.diag_extra.get(l).copied().unwrap_or(0);
                extras.push([hx, vx, dx, 0]);
            }
            for &s in &p.sources {
                sources.push([m.off + s, prob_idx as u32, s, 0]);
            }
            metas.push(m);
            off += p.len() as u32;
            rows += p.h * p.nl;
            cols += p.w * p.nl;
            xys += p.w * p.h;
            if p.diagonal {
                diags += (p.w + p.h - 1) * p.nl;
            }
        }
        let n = off;
        let total_items = rows + cols + xys + 2 * diags;
        let need = Sizes {
            cells: n,
            items: total_items,
            problems: metas.len() as u32,
            extras: extras.len() as u32,
            sources: sources.len() as u32,
        };

        if self.buffers.as_ref().is_none_or(|b| !b.size.fits(&need)) {
            let size = self
                .buffers
                .as_ref()
                .map_or(Sizes::default(), |b| b.size)
                .grown(&need);
            self.buffers = Some(self.allocate(dev, size));
            stats.reallocs += 1;
        }
        let b = self.buffers.as_ref().expect("allocated above");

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
        let (gr, gc, gd, gv, gn) = (
            fold(rows, 1),
            fold(cols, 1),
            fold(diags, 1),
            fold(xys, WORKGROUP),
            fold(n, WORKGROUP),
        );
        let params = Params {
            n_problems: problems.len() as u32,
            total_rows: rows,
            total_cols: cols,
            total_xys: xys,
            stride_rows: gr.2,
            stride_cols: gc.2,
            stride_xys: gv.2,
            total_cells: n,
            n_sources: sources.len() as u32,
            stride_cells: gn.2,
            total_diags: diags,
            stride_diags: gd.2,
            _pad: [0; 3],
        };
        queue.write_buffer(&b.params, 0, bytemuck::bytes_of(&params));
        queue.write_buffer(&b.metas, 0, bytemuck::cast_slice(&metas));
        queue.write_buffer(&b.extras, 0, bytemuck::cast_slice(&extras));
        if !sources.is_empty() {
            queue.write_buffer(&b.sources, 0, bytemuck::cast_slice(&sources));
        }
        for (p, m) in problems.iter().zip(&metas) {
            let at = m.off as u64 * 4;
            queue.write_buffer(&b.cost, at, bytemuck::cast_slice(&p.cost));
            queue.write_buffer(&b.via_penalty, at, bytemuck::cast_slice(&p.via_penalty));
        }

        let mut passes: Vec<(&wgpu::ComputePipeline, (u32, u32, u32))> =
            vec![(&self.rows, gr), (&self.cols, gc)];
        if diags > 0 {
            passes.push((&self.diag1, gd));
            passes.push((&self.diag2, gd));
        }
        passes.push((&self.vias, gv));
        // A fixed point needs at most `n` rounds (every round finalises ≥ 1 cell).
        let mut rounds = 0u32;
        loop {
            queue.write_buffer(&b.changed, 0, bytemuck::bytes_of(&0u32));
            let mut enc = dev.create_command_encoder(&Default::default());
            if rounds == 0 {
                enc.clear_buffer(&b.dirty, 0, Some(total_items as u64 * 4));
            }
            let block = if rounds == 0 {
                FIRST_ROUNDS
            } else {
                ROUNDS_PER_SUBMIT
            };
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                if rounds == 0 {
                    pass.set_pipeline(&self.init);
                    pass.set_bind_group(0, &b.group, &[]);
                    pass.dispatch_workgroups(gn.0, gn.1, 1);
                    pass.set_pipeline(&self.seed);
                    pass.set_bind_group(0, &b.group, &[]);
                    pass.dispatch_workgroups(
                        (sources.len() as u32).div_ceil(WORKGROUP).max(1),
                        1,
                        1,
                    );
                }
                for _ in 0..block {
                    for (pipeline, (wx, wy, _)) in &passes {
                        pass.set_pipeline(pipeline);
                        pass.set_bind_group(0, &b.group, &[]);
                        pass.dispatch_workgroups(*wx, *wy, 1);
                    }
                }
            }
            enc.copy_buffer_to_buffer(&b.changed, 0, &b.changed_rb, 0, 4);
            queue.submit([enc.finish()]);
            rounds += block;
            stats.submits += 1;
            let changed = read(dev, &b.changed_rb, 1, |d| d[0]).await?;
            if changed == 0 || rounds > n + ROUNDS_PER_SUBMIT {
                break;
            }
        }

        let mut enc = dev.create_command_encoder(&Default::default());
        enc.copy_buffer_to_buffer(&b.dist, 0, &b.dist_rb, 0, n as u64 * 4);
        queue.submit([enc.finish()]);
        let out = read(dev, &b.dist_rb, n, |all| {
            problems
                .iter()
                .zip(&metas)
                .map(|(p, m)| all[m.off as usize..m.off as usize + p.len()].to_vec())
                .collect()
        })
        .await?;

        stats.batches += 1;
        stats.problems += problems.len() as u64;
        stats.rounds += rounds as u64;
        stats.cells += n as u64;
        Ok(out)
    }
}

/// Map the first `len` words of `buf` and hand them to `f`.
async fn read<T>(
    dev: &wgpu::Device,
    buf: &wgpu::Buffer,
    len: u32,
    f: impl FnOnce(&[u32]) -> T,
) -> Result<T, GpuError> {
    let bytes = len as u64 * 4;
    let (tx, rx) = futures_channel::oneshot::channel();
    buf.map_async(wgpu::MapMode::Read, ..bytes, move |r| {
        let _ = tx.send(r);
    });
    // Native: drive the callback. WebGPU: no-op, the browser event loop does it.
    let _ = dev.poll(wgpu::PollType::wait_indefinitely());
    rx.await
        .map_err(|_| GpuError::Readback("callback dropped".into()))?
        .map_err(|e| GpuError::Readback(e.to_string()))?;
    let out = {
        let view = buf
            .get_mapped_range(..bytes)
            .map_err(|e| GpuError::Readback(e.to_string()))?;
        f(bytemuck::cast_slice(&view))
    };
    buf.unmap();
    Ok(out)
}
