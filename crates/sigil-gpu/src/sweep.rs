//! Batched directional sweeps on the GPU (ADR-0002, `shaders/sweep.wgsl`, `prep.wgsl`,
//! `trace.wgsl`): exact distance fields of many [`WindowProblem`]s, and fast delta-uploaded
//! goal-directed path searches ([`SweepKernel::solve_grid_paths`]) with VRAM slot reuse
//! and GPU-side target selection + backtrace.

use bytemuck::{Pod, Zeroable};
use sigil_router::{
    CellIdx, GridPath, GridProblem, INF, RoutingGrid, WindowBound, WindowProblem,
    grid::{BLOCKED, NO_OWNER},
};

use crate::solver::GpuError;

const WORKGROUP: u32 = 64;
const FIRST_ROUNDS_FULL: u32 = 24;
const ROUNDS_PER_SUBMIT_FULL: u32 = 8;
const FIRST_ROUNDS_BOUNDED: u32 = 8;
const ROUNDS_PER_SUBMIT_BOUNDED: u32 = 8;
/// Words per problem in `trace_out`: `[best_global, count, path_rev[0..count]]`.
/// Paths longer than `MAX_TRACE - 2` (2 046 steps) fall back to CPU backtrace on that
/// single problem's slice.
const MAX_TRACE: u32 = 2048;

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
    stride_sources: u32,
    contiguous_init: u32,
    _pad2: u32,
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
    n_boxes: u32,
    unit: u32,
    diag_unit: u32,
    boxes_start: u32,
    target_start: u32,
    target_len: u32,
    cell_start: u32,
    cap: u32,
    _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PrepParams {
    nx: u32,
    ny: u32,
    nl: u32,
    n_mat: u32,
    total_mat_cells: u32,
    stride_mat: u32,
    total_deltas: u32,
    stride_deltas: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct MatMeta {
    prob_off: u32,
    mat_cell_start: u32,
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    net: u32,
    _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct TraceParams {
    n_problems: u32,
    nx: u32,
    ny: u32,
    max_trace: u32,
    force: u32,
    _pad: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct TraceMeta {
    off: u32,
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    nl: u32,
    via_cost: u32,
    extra_start: u32,
    diagonal: u32,
    t_start: u32,
    t_len: u32,
    _pad: u32,
}

/// Counters of the batched GPU path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchStats {
    /// `solve_batch` / `solve_grid_paths` calls and problems solved.
    pub batches: u64,
    pub problems: u64,
    /// Rounds run and host round-trips.
    pub rounds: u64,
    pub submits: u64,
    /// Problem cells materialised or uploaded (reused VRAM slots add 0).
    pub cells: u64,
    /// Times the persistent buffers had to grow.
    pub reallocs: u64,
    /// Problems routed with an `f`-cap (`Meta.cap < INF`), and retries with `INF`.
    pub cap_used: u64,
    pub cap_retries: u64,
}

/// Element counts a set of buffers holds.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Sizes {
    cells: u32,
    items: u32,
    problems: u32,
    extras: u32,
    sources: u32,
    base_cells: u32,
    deltas: u32,
    targets: u32,
    trace_words: u32,
}

impl Sizes {
    fn fits(&self, need: &Sizes) -> bool {
        self.cells >= need.cells
            && self.items >= need.items
            && self.problems >= need.problems
            && self.extras >= need.extras
            && self.sources >= need.sources
            && self.base_cells >= need.base_cells
            && self.deltas >= need.deltas
            && self.targets >= need.targets
            && self.trace_words >= need.trace_words
    }

    fn grown(&self, need: &Sizes) -> Sizes {
        let g = |a: u32, b: u32| a.max(b).max(16).next_power_of_two();
        Sizes {
            cells: g(self.cells, need.cells),
            items: g(self.items, need.items),
            problems: g(self.problems, need.problems),
            extras: g(self.extras, need.extras),
            sources: g(self.sources, need.sources),
            base_cells: g(self.base_cells, need.base_cells),
            deltas: g(self.deltas, need.deltas),
            targets: g(self.targets, need.targets),
            trace_words: g(self.trace_words, need.trace_words),
        }
    }
}

/// Remembered VRAM slot state for `GridProblem::reuse_cost` and incremental full-board
/// slot patching.
#[derive(Clone, Default)]
struct SlotState {
    valid: bool,
    has_full_dist: bool,
    epoch: u64,
    off: u32,
    rect: [u32; 4],
    net: u32,
    dirty_cells: Vec<u32>,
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
    state: wgpu::Buffer,
    dirty: wgpu::Buffer,
    sources: wgpu::Buffer,
    changed_rb: wgpu::Buffer,
    dist_rb: wgpu::Buffer,
    group: wgpu::BindGroup,

    prep_params: wgpu::Buffer,
    mat_metas: wgpu::Buffer,
    base_cost: wgpu::Buffer,
    base_owner: wgpu::Buffer,
    base_vp: wgpu::Buffer,
    deltas: wgpu::Buffer,
    prep_group: wgpu::BindGroup,

    trace_params: wgpu::Buffer,
    trace_metas: wgpu::Buffer,
    target_list: wgpu::Buffer,
    trace_out: wgpu::Buffer,
    trace_rb: wgpu::Buffer,
    trace_group: wgpu::BindGroup,
}

pub(crate) struct SweepKernel {
    rows: wgpu::ComputePipeline,
    cols: wgpu::ComputePipeline,
    diag1: wgpu::ComputePipeline,
    diag2: wgpu::ComputePipeline,
    vias: wgpu::ComputePipeline,
    init: wgpu::ComputePipeline,
    seed: wgpu::ComputePipeline,
    sync_best: wgpu::ComputePipeline,
    start_block: wgpu::ComputePipeline,
    end_round: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,

    materialize: wgpu::ComputePipeline,
    apply_deltas: wgpu::ComputePipeline,
    prep_layout: wgpu::BindGroupLayout,

    pick_and_trace: wgpu::ComputePipeline,
    trace_layout: wgpu::BindGroupLayout,

    buffers: Option<Buffers>,
    cached_owner_epoch: u64,
    cached_grid_epoch: u64,
    owned_epoch: u64,
    owned_by_net: Vec<Vec<u32>>,
    delta_stamp: Vec<u32>,
    delta_gen: u32,
    slots: Vec<SlotState>,
}

impl SweepKernel {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let mk_layout = |label, count: u32, rw: std::ops::RangeInclusive<u32>| {
            let entries: Vec<wgpu::BindGroupLayoutEntry> = (0..count)
                .map(|i| wgpu::BindGroupLayoutEntry {
                    binding: i,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: if i == 0 {
                            wgpu::BufferBindingType::Uniform
                        } else if rw.contains(&i) {
                            wgpu::BufferBindingType::Storage { read_only: false }
                        } else {
                            wgpu::BufferBindingType::Storage { read_only: true }
                        },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                })
                .collect();
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries: &entries,
            })
        };

        let sweep_mod = device.create_shader_module(wgpu::include_wgsl!("shaders/sweep.wgsl"));
        let layout = mk_layout("sweep", 9, 5..=7);
        let sweep_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sweep"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let mk_pipe = |pl: &wgpu::PipelineLayout, module: &wgpu::ShaderModule, entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(pl),
                module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };

        let prep_mod = device.create_shader_module(wgpu::include_wgsl!("shaders/prep.wgsl"));
        let prep_layout = mk_layout("prep", 8, 6..=7);
        let prep_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("prep"),
            bind_group_layouts: &[Some(&prep_layout)],
            immediate_size: 0,
        });

        let trace_mod = device.create_shader_module(wgpu::include_wgsl!("shaders/trace.wgsl"));
        let trace_layout = mk_layout("trace", 9, 8..=8);
        let trace_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("trace"),
            bind_group_layouts: &[Some(&trace_layout)],
            immediate_size: 0,
        });

        Self {
            rows: mk_pipe(&sweep_pl, &sweep_mod, "relax_rows"),
            cols: mk_pipe(&sweep_pl, &sweep_mod, "relax_cols"),
            diag1: mk_pipe(&sweep_pl, &sweep_mod, "relax_diag1"),
            diag2: mk_pipe(&sweep_pl, &sweep_mod, "relax_diag2"),
            vias: mk_pipe(&sweep_pl, &sweep_mod, "relax_vias"),
            init: mk_pipe(&sweep_pl, &sweep_mod, "init"),
            seed: mk_pipe(&sweep_pl, &sweep_mod, "seed"),
            sync_best: mk_pipe(&sweep_pl, &sweep_mod, "sync_best"),
            start_block: mk_pipe(&sweep_pl, &sweep_mod, "start_block"),
            end_round: mk_pipe(&sweep_pl, &sweep_mod, "end_round"),
            layout,

            materialize: mk_pipe(&prep_pl, &prep_mod, "materialize_windows"),
            apply_deltas: mk_pipe(&prep_pl, &prep_mod, "apply_deltas"),
            prep_layout,

            pick_and_trace: mk_pipe(&trace_pl, &trace_mod, "pick_and_trace"),
            trace_layout,

            buffers: None,
            cached_owner_epoch: 0,
            cached_grid_epoch: 0,
            owned_epoch: 0,
            owned_by_net: Vec::new(),
            delta_stamp: Vec::new(),
            delta_gen: 0,
            slots: Vec::new(),
        }
    }

    fn allocate(&self, dev: &wgpu::Device, size: Sizes) -> Buffers {
        use wgpu::BufferUsages as U;
        let buf = |label, elems: u32, elem: u64, usage| {
            dev.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: elems.max(1) as u64 * elem,
                usage,
                mapped_at_creation: false,
            })
        };
        let st = U::STORAGE | U::COPY_DST;
        let params = buf(
            "sweep params",
            1,
            std::mem::size_of::<Params>() as u64,
            U::UNIFORM | U::COPY_DST,
        );
        let metas = buf(
            "sweep metas",
            size.problems,
            std::mem::size_of::<Meta>() as u64,
            st,
        );
        let cost = buf("sweep cost", size.cells, 4, st | U::COPY_SRC);
        let via_penalty = buf("sweep via penalty", size.cells, 4, st | U::COPY_SRC);
        let extras = buf("sweep extras", size.extras, 16, st);
        let dist = buf("sweep dist", size.cells, 4, U::STORAGE | U::COPY_SRC);
        let state = buf("sweep state", 2 + 2 * size.problems, 4, st | U::COPY_SRC);
        let dirty = buf("sweep dirty", size.items, 4, st);
        let sources = buf("sweep sources", size.sources, 16, st);
        let changed_rb = buf("sweep changed readback", 1, 4, U::MAP_READ | U::COPY_DST);
        let dist_rb = buf(
            "sweep dist readback",
            size.cells,
            4,
            U::MAP_READ | U::COPY_DST,
        );

        let prep_params = buf(
            "prep params",
            1,
            std::mem::size_of::<PrepParams>() as u64,
            U::UNIFORM | U::COPY_DST,
        );
        let mat_metas = buf(
            "prep mat metas",
            size.problems,
            std::mem::size_of::<MatMeta>() as u64,
            st,
        );
        let base_cost = buf("prep base cost", size.base_cells, 4, st);
        let base_owner = buf("prep base owner", size.base_cells, 4, st);
        let base_vp = buf("prep base vp", size.base_cells, 4, st);
        let deltas = buf("prep deltas", size.deltas, 16, st);

        let trace_params = buf(
            "trace params",
            1,
            std::mem::size_of::<TraceParams>() as u64,
            U::UNIFORM | U::COPY_DST,
        );
        let trace_metas = buf(
            "trace metas",
            size.problems,
            std::mem::size_of::<TraceMeta>() as u64,
            st,
        );
        let target_list = buf("trace targets", size.targets, 4, st);
        let trace_out = buf("trace out", size.trace_words, 4, U::STORAGE | U::COPY_SRC);
        let trace_rb = buf(
            "trace readback",
            size.trace_words,
            4,
            U::MAP_READ | U::COPY_DST,
        );

        let mk_group = |label, layout: &wgpu::BindGroupLayout, bufs: &[&wgpu::Buffer]| {
            let entries: Vec<wgpu::BindGroupEntry> = bufs
                .iter()
                .enumerate()
                .map(|(i, b)| wgpu::BindGroupEntry {
                    binding: i as u32,
                    resource: b.as_entire_binding(),
                })
                .collect();
            dev.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout,
                entries: &entries,
            })
        };

        let group = mk_group(
            "sweep",
            &self.layout,
            &[
                &params,
                &metas,
                &cost,
                &via_penalty,
                &extras,
                &dist,
                &state,
                &dirty,
                &sources,
            ],
        );
        let prep_group = mk_group(
            "prep",
            &self.prep_layout,
            &[
                &prep_params,
                &mat_metas,
                &base_cost,
                &base_owner,
                &base_vp,
                &deltas,
                &cost,
                &via_penalty,
            ],
        );
        let trace_group = mk_group(
            "trace",
            &self.trace_layout,
            &[
                &trace_params,
                &trace_metas,
                &cost,
                &via_penalty,
                &extras,
                &dist,
                &target_list,
                &state,
                &trace_out,
            ],
        );

        Buffers {
            size,
            params,
            metas,
            cost,
            via_penalty,
            extras,
            dist,
            state,
            dirty,
            sources,
            changed_rb,
            dist_rb,
            group,
            prep_params,
            mat_metas,
            base_cost,
            base_owner,
            base_vp,
            deltas,
            prep_group,
            trace_params,
            trace_metas,
            target_list,
            trace_out,
            trace_rb,
            trace_group,
        }
    }

    fn ensure_buffers(&mut self, dev: &wgpu::Device, need: &Sizes, stats: &mut BatchStats) -> bool {
        if self.buffers.as_ref().is_none_or(|b| !b.size.fits(need)) {
            let size = self
                .buffers
                .as_ref()
                .map_or(Sizes::default(), |b| b.size)
                .grown(need);
            self.buffers = Some(self.allocate(dev, size));
            self.cached_owner_epoch = 0;
            self.cached_grid_epoch = 0;
            self.slots.clear();
            stats.reallocs += 1;
            true
        } else {
            false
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
        // Invalidate slot arena cache since `solve` writes contiguous `cost` / `via_penalty`.
        self.slots.clear();

        let mut metas = Vec::with_capacity(problems.len());
        let mut extras: Vec<[u32; 4]> = Vec::new();
        let mut sources: Vec<[u32; 4]> = Vec::new();
        let mut target_vecs: Vec<[u32; 4]> = Vec::new();
        let mut rel_target_vec: Vec<Option<(u32, u32)>> = Vec::with_capacity(problems.len());
        let (mut off, mut rows, mut cols, mut xys, mut diags) = (0u32, 0u32, 0u32, 0u32, 0u32);
        let (mut any_bounded, mut all_bounded) = (false, true);
        let mut max_nl = 0u32;

        for (prob_idx, p) in problems.iter().enumerate() {
            let extra_start = extras.len() as u32;
            for l in 0..p.nl as usize {
                let [hx, vx] = p.dir_extra[l];
                let dx = p.diag_extra.get(l).copied().unwrap_or(0);
                extras.push([hx, vx, dx, 0]);
            }
            let bound = (!p.no_target).then(|| p.bound()).flatten();
            let (n_boxes, unit, diag_unit, boxes_start, rel_vec) = pack_bound(
                bound.as_ref(),
                &p.targets,
                extra_start,
                &mut extras,
                &mut target_vecs,
            );
            if bound.is_some() {
                any_bounded = true;
            } else if !p.no_target {
                all_bounded = false;
            }
            rel_target_vec.push(rel_vec);

            if !p.no_target {
                for &s in &p.sources {
                    let is_tgt = u32::from(n_boxes > 0 && p.targets.binary_search(&s).is_ok());
                    sources.push([off + s, prob_idx as u32, s, is_tgt]);
                }
            }

            metas.push(Meta {
                off,
                w: p.w,
                h: p.h,
                nl: p.nl,
                rows_start: rows,
                cols_start: cols,
                xys_start: xys,
                via_cost: p.via_cost,
                extra_start,
                diags_start: diags,
                diagonal: u32::from(p.diagonal),
                n_boxes,
                unit,
                diag_unit,
                boxes_start,
                target_start: 0,
                target_len: 0,
                cell_start: off,
                cap: INF,
                _pad1: 0,
            });
            off += p.len() as u32;
            rows += p.h * p.nl;
            cols += p.w * p.nl;
            xys += (p.w * p.h).div_ceil(32);
            max_nl = max_nl.max(p.nl);
            if p.diagonal {
                diags += (p.w + p.h - 1) * p.nl;
            }
        }

        let n_sources = sources.len() as u32;
        for (m, rel) in metas.iter_mut().zip(rel_target_vec) {
            if let Some((v, t_len)) = rel {
                m.target_start = (n_sources + v) * 4;
                m.target_len = t_len;
            }
        }
        sources.extend_from_slice(&target_vecs);

        let n = off;
        let total_items = rows + cols + xys + 2 * diags;
        let need = Sizes {
            cells: n,
            items: total_items,
            problems: metas.len() as u32,
            extras: extras.len() as u32,
            sources: sources.len() as u32,
            ..Sizes::default()
        };
        self.ensure_buffers(dev, &need, stats);
        let b = self.buffers.as_ref().expect("allocated above");

        let max_dim = dev.limits().max_compute_workgroups_per_dimension;
        let fold = |items: u32, per: u32| fold_2d(items, per, max_dim);
        let (gr, gc, gd, gv, gn, gs) = (
            fold(rows, 1),
            fold(cols, 1),
            fold(diags, 1),
            fold(xys, WORKGROUP),
            fold(n.max(problems.len() as u32), WORKGROUP),
            fold(n_sources, WORKGROUP),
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
            n_sources,
            stride_cells: gn.2,
            total_diags: diags,
            stride_diags: gd.2,
            stride_sources: gs.2,
            contiguous_init: 1,
            _pad2: 0,
        };
        queue.write_buffer(&b.params, 0, bytemuck::bytes_of(&params));
        queue.write_buffer(&b.metas, 0, bytemuck::cast_slice(&metas));
        queue.write_buffer(&b.extras, 0, bytemuck::cast_slice(&extras));
        if !sources.is_empty() {
            queue.write_buffer(&b.sources, 0, bytemuck::cast_slice(&sources));
        }
        for (p, m) in problems.iter().zip(&metas) {
            if !p.no_target {
                let at = m.off as u64 * 4;
                queue.write_buffer(&b.cost, at, bytemuck::cast_slice(&p.cost));
                queue.write_buffer(&b.via_penalty, at, bytemuck::cast_slice(&p.via_penalty));
            }
        }

        let mut passes: Vec<(&wgpu::ComputePipeline, (u32, u32, u32))> =
            vec![(&self.rows, gr), (&self.cols, gc)];
        if diags > 0 {
            passes.push((&self.diag1, gd));
            passes.push((&self.diag2, gd));
        }
        if max_nl > 1 {
            passes.push((&self.vias, gv));
        }

        let (first_rounds, step_rounds) = if all_bounded {
            (FIRST_ROUNDS_BOUNDED, ROUNDS_PER_SUBMIT_BOUNDED)
        } else {
            (FIRST_ROUNDS_FULL, ROUNDS_PER_SUBMIT_FULL)
        };

        let mut rounds = 0u32;
        if n_sources == 0 {
            let mut enc = dev.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.init);
                pass.set_bind_group(0, &b.group, &[]);
                pass.dispatch_workgroups(gn.0, gn.1, 1);
            }
            enc.copy_buffer_to_buffer(&b.dist, 0, &b.dist_rb, 0, n as u64 * 4);
            queue.submit([enc.finish()]);
            stats.submits += 1;
        } else {
            loop {
                let mut enc = dev.create_command_encoder(&Default::default());
                if rounds == 0 && total_items > 0 {
                    enc.clear_buffer(&b.dirty, 0, Some(total_items as u64 * 4));
                }
                let block = if rounds == 0 {
                    first_rounds
                } else {
                    step_rounds
                };
                {
                    let mut pass = enc.begin_compute_pass(&Default::default());
                    pass.set_pipeline(&self.start_block);
                    pass.set_bind_group(0, &b.group, &[]);
                    pass.dispatch_workgroups(1, 1, 1);
                    if rounds == 0 {
                        pass.set_pipeline(&self.init);
                        pass.set_bind_group(0, &b.group, &[]);
                        pass.dispatch_workgroups(gn.0, gn.1, 1);
                        pass.set_pipeline(&self.seed);
                        pass.set_bind_group(0, &b.group, &[]);
                        pass.dispatch_workgroups(gs.0, gs.1, 1);
                        if any_bounded {
                            pass.set_pipeline(&self.sync_best);
                            pass.set_bind_group(0, &b.group, &[]);
                            pass.dispatch_workgroups(1, 1, 1);
                        }
                    }
                    for r in 0..block {
                        let last_idx = passes.len() - 1;
                        for (pi, (pipeline, (wx, wy, _))) in passes.iter().enumerate() {
                            pass.set_pipeline(pipeline);
                            pass.set_bind_group(0, &b.group, &[]);
                            pass.dispatch_workgroups(*wx, *wy, 1);
                            if any_bounded && pi < last_idx {
                                pass.set_pipeline(&self.sync_best);
                                pass.set_bind_group(0, &b.group, &[]);
                                pass.dispatch_workgroups(1, 1, 1);
                            }
                        }
                        if r + 1 < block {
                            pass.set_pipeline(&self.end_round);
                            pass.set_bind_group(0, &b.group, &[]);
                            pass.dispatch_workgroups(1, 1, 1);
                        } else if any_bounded {
                            pass.set_pipeline(&self.sync_best);
                            pass.set_bind_group(0, &b.group, &[]);
                            pass.dispatch_workgroups(1, 1, 1);
                        }
                    }
                }
                enc.copy_buffer_to_buffer(&b.state, 0, &b.changed_rb, 0, 4);
                queue.submit([enc.finish()]);
                rounds += block;
                stats.submits += 1;
                let changed = read(dev, &b.changed_rb, 1, |d| d[0]).await?;
                if changed == 0 || rounds > n + step_rounds {
                    break;
                }
            }
            let mut enc = dev.create_command_encoder(&Default::default());
            enc.copy_buffer_to_buffer(&b.dist, 0, &b.dist_rb, 0, n as u64 * 4);
            queue.submit([enc.finish()]);
        }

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

    /// Fast GPU path: upload `base` only when `(owner_epoch, grid_epoch)` advances,
    /// materialise `(cost, via_penalty)` in VRAM from sparse `CellDelta`s (skipping slots
    /// with `reuse_cost`), run interval-trimmed bounded sweeps with an in-kernel exact
    /// `f`-cap (`Meta.cap`), and pick + backtrace the winning path in VRAM in the same
    /// submit. Problems returning `None` under the cap are retried once with `cap = INF`
    /// while reusing their already-materialised VRAM slots.
    pub(crate) async fn solve_grid_paths(
        &mut self,
        dev: &wgpu::Device,
        queue: &wgpu::Queue,
        base: &RoutingGrid,
        epochs: (u64, u64),
        problems: &[GridProblem],
        stats: &mut BatchStats,
    ) -> Result<Vec<GridPath>, GpuError> {
        if problems.is_empty() {
            return Ok(Vec::new());
        }
        let (mut results, retry_idx) = self
            .solve_grid_paths_inner(dev, queue, base, epochs, problems, true, stats)
            .await?;
        if !retry_idx.is_empty() {
            stats.cap_retries += retry_idx.len() as u64;
            let retry_probs: Vec<GridProblem> = retry_idx
                .iter()
                .map(|&i| {
                    let mut p = problems[i].clone();
                    p.reuse_cost = true;
                    p
                })
                .collect();
            let (retry_res, _) = self
                .solve_grid_paths_inner(dev, queue, base, epochs, &retry_probs, false, stats)
                .await?;
            for (i, r) in retry_idx.into_iter().zip(retry_res) {
                results[i] = r;
            }
        }
        Ok(results)
    }

    #[allow(clippy::too_many_arguments)]
    async fn solve_grid_paths_inner(
        &mut self,
        dev: &wgpu::Device,
        queue: &wgpu::Queue,
        base: &RoutingGrid,
        (owner_epoch, grid_epoch): (u64, u64),
        problems: &[GridProblem],
        allow_cap: bool,
        stats: &mut BatchStats,
    ) -> Result<(Vec<GridPath>, Vec<usize>), GpuError> {
        if problems.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let max_buf_cells =
            (dev.limits().max_storage_buffer_binding_size / 4).min(u32::MAX as u64) as u32;
        let base_cells = base.len() as u32;

        // If a huge batch of un-reused problems exceeds half the max storage binding size,
        // split into sub-batches that fit comfortably.
        let sum_cells: u64 = problems
            .iter()
            .map(|p| {
                let (x0, y0, x1, y1) = p.window.unwrap_or((0, 0, base.nx - 1, base.ny - 1));
                let w = x1.min(base.nx - 1) - x0 + 1;
                let h = y1.min(base.ny - 1) - y0 + 1;
                w as u64 * h as u64 * base.nl as u64
            })
            .sum();
        if sum_cells > (max_buf_cells / 2) as u64 && problems.len() > 1 {
            let mid = problems.len() / 2;
            let (mut left, mut left_retry) = Box::pin(self.solve_grid_paths_inner(
                dev,
                queue,
                base,
                (owner_epoch, grid_epoch),
                &problems[..mid],
                allow_cap,
                stats,
            ))
            .await?;
            let (right, right_retry) = Box::pin(self.solve_grid_paths_inner(
                dev,
                queue,
                base,
                (owner_epoch, grid_epoch),
                &problems[mid..],
                allow_cap,
                stats,
            ))
            .await?;
            left.extend(right);
            left_retry.extend(right_retry.into_iter().map(|i| mid + i));
            return Ok((left, left_retry));
        }

        let mut seen_slots = 0u64;
        let mut unique_slots = true;
        let mut max_slot = 0u32;
        for p in problems {
            max_slot = max_slot.max(p.slot);
            if p.slot < 64 {
                let bit = 1u64 << p.slot;
                if (seen_slots & bit) != 0 {
                    unique_slots = false;
                }
                seen_slots |= bit;
            } else {
                unique_slots = false;
            }
        }
        let use_slot_arena =
            unique_slots && (max_slot as u64 + 1) * (base_cells as u64) <= max_buf_cells as u64;
        if !use_slot_arena {
            self.slots.clear();
        }
        if self.owned_epoch != owner_epoch {
            self.owned_by_net.clear();
            for (i, &o) in base.owner.iter().enumerate() {
                if o != NO_OWNER {
                    let ou = o as usize;
                    if self.owned_by_net.len() <= ou {
                        self.owned_by_net.resize_with(ou + 1, Vec::new);
                    }
                    self.owned_by_net[ou].push(i as u32);
                }
            }
            self.owned_epoch = owner_epoch;
        }

        let dir_extra: Vec<[u32; 2]> = (0..base.nl as usize)
            .map(|l| [base.dir_extra[2 * l], base.dir_extra[2 * l + 1]])
            .collect();
        let grid_plane = base.nx * base.ny;

        // First compute an upper bound on buffer capacities and call `ensure_buffers`
        // BEFORE checking `self.slots`, so any reallocation cleanly invalidates slots.
        struct Geom {
            x0: u32,
            y0: u32,
            w: u32,
            h: u32,
            p_len: u32,
            off: u32,
            local_targets: Vec<u32>,
            no_target: bool,
        }
        let mut geoms = Vec::with_capacity(problems.len());
        let mut running_off = 0u32;
        let (mut sum_p_cells, mut rows, mut cols, mut xys, mut diags) =
            (0u32, 0u32, 0u32, 0u32, 0u32);
        let mut max_off_end = 0u32;
        let mut max_sources_cap = 0u32;
        let mut max_targets_cap = 0u32;
        // Upper bound on `extras`: nl + 16 boxes + nl * (nl + 1) * 5 way vec4s per problem.
        let extras_per_prob = base.nl + 16 + base.nl * (base.nl + 2) * 5;

        for p in problems {
            let (x0, y0, x1, y1) = p.window.unwrap_or((0, 0, base.nx - 1, base.ny - 1));
            let (x1, y1) = (x1.min(base.nx - 1), y1.min(base.ny - 1));
            let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);
            let plane = w * h;
            let p_len = plane * base.nl;
            let off = if use_slot_arena {
                p.slot * base_cells
            } else {
                let o = running_off;
                running_off += p_len;
                o
            };
            max_off_end = max_off_end.max(off + p_len);

            let to_local = |c: CellIdx| -> Option<u32> {
                let (l, r) = (c / grid_plane, c % grid_plane);
                let (x, y) = (r % base.nx, r / base.nx);
                ((x0..x0 + w).contains(&x) && (y0..y0 + h).contains(&y))
                    .then(|| l * plane + (y - y0) * w + (x - x0))
            };
            let mut local_targets: Vec<u32> =
                p.targets.iter().filter_map(|&t| to_local(t)).collect();
            local_targets.sort_unstable();
            local_targets.dedup();
            let goal_req = p.min_step > 0 && !p.targets.is_empty();
            let no_target = goal_req && local_targets.is_empty();

            max_sources_cap += p.sources.len() as u32 + local_targets.len().div_ceil(4) as u32;
            max_targets_cap += local_targets.len() as u32;
            sum_p_cells += p_len;
            rows += h * base.nl;
            cols += w * base.nl;
            xys += plane.div_ceil(32);
            if base.diagonal {
                diags += (w + h - 1) * base.nl;
            }
            geoms.push(Geom {
                x0,
                y0,
                w,
                h,
                p_len,
                off,
                local_targets,
                no_target,
            });
        }

        let max_owned = self
            .owned_by_net
            .iter()
            .map(|v| v.len() as u32)
            .max()
            .unwrap_or(0);
        let prev_dirty_sum: u32 = self.slots.iter().map(|s| s.dirty_cells.len() as u32).sum();
        let max_deltas: u32 = problems
            .iter()
            .map(|p| p.deltas.len() as u32 + 2 * max_owned)
            .sum::<u32>()
            + prev_dirty_sum;
        let trace_words = 1 + problems.len() as u32 * MAX_TRACE;
        let total_items = rows + cols + xys + 2 * diags;
        let need = Sizes {
            cells: max_off_end.max(sum_p_cells),
            items: total_items,
            problems: problems.len() as u32,
            extras: problems.len() as u32 * extras_per_prob,
            sources: max_sources_cap,
            base_cells,
            deltas: max_deltas,
            targets: max_targets_cap,
            trace_words,
        };
        self.ensure_buffers(dev, &need, stats);

        let mut metas = Vec::with_capacity(problems.len());
        let mut trace_metas = Vec::with_capacity(problems.len());
        let mut mat_metas: Vec<MatMeta> = Vec::new();
        let mut gpu_deltas: Vec<[u32; 4]> = Vec::new();
        let mut extras: Vec<[u32; 4]> = Vec::new();
        let mut sources: Vec<[u32; 4]> = Vec::new();
        let mut target_vecs: Vec<[u32; 4]> = Vec::new();
        let mut target_list: Vec<u32> = Vec::new();
        let mut rel_target_vec: Vec<Option<(u32, u32)>> = Vec::with_capacity(problems.len());

        let (mut init_cells, mut mat_cells) = (0u32, 0u32);
        let (mut r_cur, mut c_cur, mut xy_cur, mut d_cur) = (0u32, 0u32, 0u32, 0u32);
        let (mut any_bounded, mut all_bounded) = (false, true);
        let (mut any_kept_dist, mut all_kept_dist) = (false, true);
        let mut est_max_dist = 0u32;

        for (prob_idx, (p, gm)) in problems.iter().zip(&geoms).enumerate() {
            let rect = [gm.x0, gm.y0, gm.w, gm.h];
            let is_full = rect == [0, 0, base.nx, base.ny];
            let plane = gm.w * gm.h;
            let slot_same_epoch = use_slot_arena
                && self.cached_owner_epoch == owner_epoch
                && self.cached_grid_epoch == grid_epoch
                && self.slots.get(p.slot as usize).is_some_and(|s| {
                    s.valid && s.epoch == grid_epoch && s.off == gm.off && s.rect == rect
                });
            let can_reuse =
                slot_same_epoch && p.reuse_cost && self.slots[p.slot as usize].net == p.net;
            let can_patch_full = !can_reuse && slot_same_epoch && is_full;
            let can_keep_dist = can_reuse
                && self.slots[p.slot as usize].has_full_dist
                && p.added_from > 0
                && p.added_from <= p.sources.len();

            let mut next_dirty: Option<Vec<u32>> = None;
            if can_patch_full {
                if self.delta_stamp.len() < base_cells as usize {
                    self.delta_stamp.resize(base_cells as usize, 0);
                }
                self.delta_gen = self.delta_gen.wrapping_add(1);
                if self.delta_gen == 0 {
                    self.delta_stamp.fill(0);
                    self.delta_gen = 1;
                }
                let stamp = self.delta_gen;
                let eff_base = |c: u32, net: u32| -> u32 {
                    let bc = base.cost[c as usize];
                    let o = base.owner[c as usize];
                    if bc != BLOCKED && (o == NO_OWNER || o == net) {
                        bc
                    } else {
                        INF
                    }
                };
                let mut new_dirty = Vec::with_capacity(p.deltas.len());
                for d in &p.deltas {
                    let c = d.cell;
                    if self.delta_stamp[c as usize] != stamp {
                        self.delta_stamp[c as usize] = stamp;
                        let o = base.owner[c as usize];
                        let eff_c = if d.cost != BLOCKED && (o == NO_OWNER || o == p.net) {
                            d.cost
                        } else {
                            INF
                        };
                        gpu_deltas.push([gm.off + c, eff_c, d.via_penalty, 0]);
                        new_dirty.push(c);
                    }
                }
                let prev_slot = &self.slots[p.slot as usize];
                let old_net = prev_slot.net;
                if old_net != p.net {
                    for net_id in [old_net, p.net] {
                        if let Some(owned) = self.owned_by_net.get(net_id as usize) {
                            for &c in owned {
                                if self.delta_stamp[c as usize] != stamp {
                                    self.delta_stamp[c as usize] = stamp;
                                    gpu_deltas.push([
                                        gm.off + c,
                                        eff_base(c, p.net),
                                        base.via_penalty[c as usize],
                                        0,
                                    ]);
                                }
                            }
                        }
                    }
                }
                for &c in &prev_slot.dirty_cells {
                    if self.delta_stamp[c as usize] != stamp {
                        self.delta_stamp[c as usize] = stamp;
                        gpu_deltas.push([
                            gm.off + c,
                            eff_base(c, p.net),
                            base.via_penalty[c as usize],
                            0,
                        ]);
                    }
                }
                next_dirty = Some(new_dirty);
            } else if !can_reuse {
                mat_metas.push(MatMeta {
                    prob_off: gm.off,
                    mat_cell_start: mat_cells,
                    x0: gm.x0,
                    y0: gm.y0,
                    w: gm.w,
                    h: gm.h,
                    net: p.net,
                    _pad: 0,
                });
                mat_cells += gm.p_len;
                let mut new_dirty = Vec::with_capacity(if is_full { p.deltas.len() } else { 0 });
                for d in &p.deltas {
                    let (l, r) = (d.cell / grid_plane, d.cell % grid_plane);
                    let (x, y) = (r % base.nx, r / base.nx);
                    if (gm.x0..gm.x0 + gm.w).contains(&x) && (gm.y0..gm.y0 + gm.h).contains(&y) {
                        let loc = l * plane + (y - gm.y0) * gm.w + (x - gm.x0);
                        let o = base.owner[d.cell as usize];
                        let eff_c = if d.cost != BLOCKED && (o == NO_OWNER || o == p.net) {
                            d.cost
                        } else {
                            INF
                        };
                        gpu_deltas.push([gm.off + loc, eff_c, d.via_penalty, 0]);
                        if is_full {
                            new_dirty.push(d.cell);
                        }
                    }
                }
                next_dirty = Some(new_dirty);
            }

            let want_unpruned = p.full_field || can_keep_dist;
            let goal_req = p.min_step > 0 && !p.targets.is_empty();
            let bound = (!gm.no_target && goal_req && !want_unpruned)
                .then(|| {
                    WindowBound::new(
                        gm.w,
                        gm.h,
                        base.nl,
                        &dir_extra,
                        p.via_cost,
                        base.diagonal,
                        p.min_step,
                        &gm.local_targets,
                    )
                })
                .flatten();

            let to_local = |c: CellIdx| -> Option<u32> {
                let (l, r) = (c / grid_plane, c % grid_plane);
                let (x, y) = (r % base.nx, r / base.nx);
                ((gm.x0..gm.x0 + gm.w).contains(&x) && (gm.y0..gm.y0 + gm.h).contains(&y))
                    .then(|| l * plane + (y - gm.y0) * gm.w + (x - gm.x0))
            };
            let src_slice = if can_keep_dist {
                &p.sources[p.added_from..]
            } else {
                &p.sources[..]
            };
            let mut local_sources: Vec<u32> = if gm.no_target {
                Vec::new()
            } else {
                src_slice.iter().filter_map(|&s| to_local(s)).collect()
            };
            local_sources.sort_unstable();
            local_sources.dedup();

            if can_keep_dist {
                any_kept_dist = true;
            } else if !gm.no_target {
                all_kept_dist = false;
            }

            if let Some(b) = &bound {
                let mut best_est = u32::MAX;
                let step = (local_sources.len() / 64).max(1);
                for &s in local_sources.iter().step_by(step) {
                    let (sl, sr) = (s / plane, s % plane);
                    best_est = best_est.min(b.h(sr % gm.w, sr / gm.w, sl) / b.unit.max(1));
                }
                if best_est < u32::MAX {
                    est_max_dist = est_max_dist.max(best_est);
                }
            } else if !gm.no_target && !can_keep_dist {
                est_max_dist = u32::MAX;
            }

            let extra_start = extras.len() as u32;
            for (l, &[hx, vx]) in dir_extra.iter().enumerate() {
                let dx = base.diag_extra.get(l).copied().unwrap_or(0);
                extras.push([hx, vx, dx, 0]);
            }
            let (n_boxes, unit, diag_unit, boxes_start, rel_vec) = pack_bound(
                bound.as_ref(),
                &gm.local_targets,
                extra_start,
                &mut extras,
                &mut target_vecs,
            );
            if bound.is_some() {
                any_bounded = true;
            } else if !gm.no_target {
                all_bounded = false;
            }
            rel_target_vec.push(rel_vec);

            for &s in &local_sources {
                let is_tgt = u32::from(n_boxes > 0 && gm.local_targets.binary_search(&s).is_ok());
                sources.push([gm.off + s, prob_idx as u32, s, is_tgt]);
            }

            let t_start = target_list.len() as u32;
            let t_len = if gm.no_target {
                0
            } else {
                target_list.extend_from_slice(&gm.local_targets);
                gm.local_targets.len() as u32
            };

            let cell_start = init_cells;
            if !can_keep_dist {
                init_cells += gm.p_len;
            }

            let cap = initial_cap(
                bound.as_ref(),
                &local_sources,
                gm.w,
                gm.h,
                plane,
                p.via_cost,
                allow_cap,
            );
            if cap != INF {
                stats.cap_used += 1;
            }
            metas.push(Meta {
                off: gm.off,
                w: gm.w,
                h: gm.h,
                nl: base.nl,
                rows_start: r_cur,
                cols_start: c_cur,
                xys_start: xy_cur,
                via_cost: p.via_cost,
                extra_start,
                diags_start: d_cur,
                diagonal: u32::from(base.diagonal),
                n_boxes,
                unit,
                diag_unit,
                boxes_start,
                target_start: 0,
                target_len: 0,
                cell_start,
                cap,
                _pad1: 0,
            });
            trace_metas.push(TraceMeta {
                off: gm.off,
                x0: gm.x0,
                y0: gm.y0,
                w: gm.w,
                h: gm.h,
                nl: base.nl,
                via_cost: p.via_cost,
                extra_start,
                diagonal: u32::from(base.diagonal),
                t_start,
                t_len,
                _pad: 0,
            });

            if use_slot_arena {
                let idx = p.slot as usize;
                if self.slots.len() <= idx {
                    self.slots.resize_with(idx + 1, SlotState::default);
                }
                let dirty_cells = match next_dirty {
                    Some(d) => d,
                    None => std::mem::take(&mut self.slots[idx].dirty_cells),
                };
                self.slots[idx] = SlotState {
                    valid: true,
                    has_full_dist: !gm.no_target && bound.is_none(),
                    epoch: grid_epoch,
                    off: gm.off,
                    rect,
                    net: p.net,
                    dirty_cells,
                };
            }

            r_cur += gm.h * base.nl;
            c_cur += gm.w * base.nl;
            xy_cur += plane.div_ceil(32);
            if base.diagonal {
                d_cur += (gm.w + gm.h - 1) * base.nl;
            }
        }

        let n_sources = sources.len() as u32;
        for (m, rel) in metas.iter_mut().zip(rel_target_vec) {
            if let Some((v, t_len)) = rel {
                m.target_start = (n_sources + v) * 4;
                m.target_len = t_len;
            }
        }
        sources.extend_from_slice(&target_vecs);
        debug_assert!(
            extras.len() as u32 <= need.extras
                && sources.len() as u32 <= need.sources
                && gpu_deltas.len() as u32 <= need.deltas
        );

        let b = self.buffers.as_ref().expect("allocated above");
        let need_prep = !mat_metas.is_empty() || !gpu_deltas.is_empty();
        if !mat_metas.is_empty() {
            if self.cached_owner_epoch != owner_epoch {
                queue.write_buffer(&b.base_owner, 0, bytemuck::cast_slice(&base.owner));
                self.cached_owner_epoch = owner_epoch;
            }
            if self.cached_grid_epoch != grid_epoch {
                queue.write_buffer(&b.base_cost, 0, bytemuck::cast_slice(&base.cost));
                queue.write_buffer(&b.base_vp, 0, bytemuck::cast_slice(&base.via_penalty));
                self.cached_grid_epoch = grid_epoch;
            }
        }

        let max_dim = dev.limits().max_compute_workgroups_per_dimension;
        let fold = |items: u32, per: u32| fold_2d(items, per, max_dim);
        let (gr, gc, gd, gv, gn, gs, gm, gdelt) = (
            fold(rows, 1),
            fold(cols, 1),
            fold(diags, 1),
            fold(xys, WORKGROUP),
            fold(init_cells.max(problems.len() as u32), WORKGROUP),
            fold(n_sources, WORKGROUP),
            fold(mat_cells, WORKGROUP),
            fold(gpu_deltas.len() as u32, WORKGROUP),
        );

        let contiguous_init = u32::from(metas.iter().all(|m| m.off == m.cell_start));
        let params = Params {
            n_problems: problems.len() as u32,
            total_rows: rows,
            total_cols: cols,
            total_xys: xys,
            stride_rows: gr.2,
            stride_cols: gc.2,
            stride_xys: gv.2,
            total_cells: init_cells,
            n_sources,
            stride_cells: gn.2,
            total_diags: diags,
            stride_diags: gd.2,
            stride_sources: gs.2,
            contiguous_init,
            _pad2: 0,
        };
        queue.write_buffer(&b.params, 0, bytemuck::bytes_of(&params));
        queue.write_buffer(&b.metas, 0, bytemuck::cast_slice(&metas));
        queue.write_buffer(&b.extras, 0, bytemuck::cast_slice(&extras));
        if !sources.is_empty() {
            queue.write_buffer(&b.sources, 0, bytemuck::cast_slice(&sources));
        }
        queue.write_buffer(&b.trace_metas, 0, bytemuck::cast_slice(&trace_metas));
        if !target_list.is_empty() {
            queue.write_buffer(&b.target_list, 0, bytemuck::cast_slice(&target_list));
        }
        if need_prep {
            let prep_params = PrepParams {
                nx: base.nx,
                ny: base.ny,
                nl: base.nl,
                n_mat: mat_metas.len() as u32,
                total_mat_cells: mat_cells,
                stride_mat: gm.2,
                total_deltas: gpu_deltas.len() as u32,
                stride_deltas: gdelt.2,
            };
            queue.write_buffer(&b.prep_params, 0, bytemuck::bytes_of(&prep_params));
            if !mat_metas.is_empty() {
                queue.write_buffer(&b.mat_metas, 0, bytemuck::cast_slice(&mat_metas));
            }
            if !gpu_deltas.is_empty() {
                queue.write_buffer(&b.deltas, 0, bytemuck::cast_slice(&gpu_deltas));
            }
        }

        let mut passes: Vec<(&wgpu::ComputePipeline, (u32, u32, u32))> =
            vec![(&self.rows, gr), (&self.cols, gc)];
        if diags > 0 {
            passes.push((&self.diag1, gd));
            passes.push((&self.diag2, gd));
        }
        if base.nl > 1 {
            passes.push((&self.vias, gv));
        }

        let (first_rounds, step_rounds) = if any_kept_dist && all_kept_dist {
            (4, 4)
        } else if !all_bounded {
            (FIRST_ROUNDS_FULL, ROUNDS_PER_SUBMIT_FULL)
        } else if est_max_dist <= 20 {
            (5, 6)
        } else if est_max_dist <= 80 {
            (8, 8)
        } else {
            (12, 8)
        };

        let mut rounds = 0u32;
        if n_sources == 0 && !any_kept_dist {
            // Still materialise / patch any `!reuse_cost` slots so future calls see
            // valid costs in VRAM.
            if need_prep {
                let mut enc = dev.create_command_encoder(&Default::default());
                {
                    let mut pass = enc.begin_compute_pass(&Default::default());
                    if !mat_metas.is_empty() {
                        pass.set_pipeline(&self.materialize);
                        pass.set_bind_group(0, &b.prep_group, &[]);
                        pass.dispatch_workgroups(gm.0, gm.1, 1);
                    }
                    if !gpu_deltas.is_empty() {
                        pass.set_pipeline(&self.apply_deltas);
                        pass.set_bind_group(0, &b.prep_group, &[]);
                        pass.dispatch_workgroups(gdelt.0, gdelt.1, 1);
                    }
                }
                queue.submit([enc.finish()]);
                stats.submits += 1;
            }
            stats.batches += 1;
            stats.problems += problems.len() as u64;
            stats.cells += mat_cells as u64;
            let retry_idx: Vec<usize> = metas
                .iter()
                .enumerate()
                .filter_map(|(i, m)| (m.cap != INF).then_some(i))
                .collect();
            return Ok((vec![None; problems.len()], retry_idx));
        }

        let raw_trace: Vec<u32> = loop {
            let block = if n_sources == 0 {
                0
            } else if rounds == 0 {
                first_rounds
            } else {
                step_rounds
            };
            let force = u32::from(n_sources == 0 || rounds + block > sum_p_cells + step_rounds);
            let trace_params = TraceParams {
                n_problems: problems.len() as u32,
                nx: base.nx,
                ny: base.ny,
                max_trace: MAX_TRACE,
                force,
                _pad: [0; 3],
            };
            queue.write_buffer(&b.trace_params, 0, bytemuck::bytes_of(&trace_params));

            let mut enc = dev.create_command_encoder(&Default::default());
            if rounds == 0 && total_items > 0 {
                enc.clear_buffer(&b.dirty, 0, Some(total_items as u64 * 4));
            }
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.start_block);
                pass.set_bind_group(0, &b.group, &[]);
                pass.dispatch_workgroups(1, 1, 1);
                if rounds == 0 {
                    if !mat_metas.is_empty() {
                        pass.set_pipeline(&self.materialize);
                        pass.set_bind_group(0, &b.prep_group, &[]);
                        pass.dispatch_workgroups(gm.0, gm.1, 1);
                    }
                    if !gpu_deltas.is_empty() {
                        pass.set_pipeline(&self.apply_deltas);
                        pass.set_bind_group(0, &b.prep_group, &[]);
                        pass.dispatch_workgroups(gdelt.0, gdelt.1, 1);
                    }
                    pass.set_pipeline(&self.init);
                    pass.set_bind_group(0, &b.group, &[]);
                    pass.dispatch_workgroups(gn.0, gn.1, 1);
                    if n_sources > 0 {
                        pass.set_pipeline(&self.seed);
                        pass.set_bind_group(0, &b.group, &[]);
                        pass.dispatch_workgroups(gs.0, gs.1, 1);
                    }
                    if any_bounded {
                        pass.set_pipeline(&self.sync_best);
                        pass.set_bind_group(0, &b.group, &[]);
                        pass.dispatch_workgroups(1, 1, 1);
                    }
                }
                for r in 0..block {
                    let last_idx = passes.len() - 1;
                    for (pi, (pipeline, (wx, wy, _))) in passes.iter().enumerate() {
                        pass.set_pipeline(pipeline);
                        pass.set_bind_group(0, &b.group, &[]);
                        pass.dispatch_workgroups(*wx, *wy, 1);
                        if any_bounded && pi < last_idx {
                            pass.set_pipeline(&self.sync_best);
                            pass.set_bind_group(0, &b.group, &[]);
                            pass.dispatch_workgroups(1, 1, 1);
                        }
                    }
                    if r + 1 < block {
                        pass.set_pipeline(&self.end_round);
                        pass.set_bind_group(0, &b.group, &[]);
                        pass.dispatch_workgroups(1, 1, 1);
                    } else if any_bounded {
                        pass.set_pipeline(&self.sync_best);
                        pass.set_bind_group(0, &b.group, &[]);
                        pass.dispatch_workgroups(1, 1, 1);
                    }
                }
                // Fused in the same submit: exits immediately on line 1 if `state[0] != 0`,
                // else picks best target and backtraces paths into `trace_out` right now.
                pass.set_pipeline(&self.pick_and_trace);
                pass.set_bind_group(0, &b.trace_group, &[]);
                pass.dispatch_workgroups(problems.len() as u32, 1, 1);
            }
            // Copy `state[0]` first; if converged, `trace_out[1..]` holds the paths.
            enc.copy_buffer_to_buffer(&b.trace_out, 0, &b.trace_rb, 0, trace_words as u64 * 4);
            queue.submit([enc.finish()]);
            rounds += block;
            stats.submits += 1;

            let (changed, maybe_words) = read(dev, &b.trace_rb, trace_words, |words| {
                let chg = words[0];
                if chg == 0 || force != 0 {
                    (0, Some(words.to_vec()))
                } else {
                    (chg, None)
                }
            })
            .await?;
            if changed == 0 {
                break maybe_words.expect("copied on convergence");
            }
        };

        let mut results = Vec::with_capacity(problems.len());
        let mut retry_idx = Vec::new();
        for (prob_idx, gm) in geoms.iter().enumerate() {
            let base_w = 1 + prob_idx * MAX_TRACE as usize;
            let best_g = raw_trace[base_w];
            let count = raw_trace[base_w + 1];
            if best_g == INF {
                if metas[prob_idx].cap != INF {
                    retry_idx.push(prob_idx);
                }
                results.push(None);
            } else if count != INF {
                let slice = &raw_trace[base_w + 2..base_w + 2 + count as usize];
                let path: Vec<CellIdx> = slice.iter().rev().copied().collect();
                results.push(Some((best_g, path)));
            } else {
                // Path exceeded `MAX_TRACE - 2` steps: read back this single problem's
                // distance/cost/vp slices and backtrace on the CPU.
                let info = FallbackInfo {
                    off: gm.off,
                    x0: gm.x0,
                    y0: gm.y0,
                    w: gm.w,
                    h: gm.h,
                    p_len: gm.p_len,
                    via_cost: problems[prob_idx].via_cost,
                };
                let path = self
                    .fallback_backtrace(dev, queue, base, &dir_extra, info, best_g)
                    .await?;
                results.push(Some((best_g, path)));
            }
        }

        stats.batches += 1;
        stats.problems += problems.len() as u64;
        stats.rounds += rounds as u64;
        stats.cells += mat_cells as u64;
        Ok((results, retry_idx))
    }

    async fn fallback_backtrace(
        &self,
        dev: &wgpu::Device,
        queue: &wgpu::Queue,
        base: &RoutingGrid,
        dir_extra: &[[u32; 2]],
        info: FallbackInfo,
        best_g: CellIdx,
    ) -> Result<Vec<CellIdx>, GpuError> {
        let b = self.buffers.as_ref().expect("allocated");
        let FallbackInfo {
            off,
            x0,
            y0,
            w,
            h,
            p_len,
            via_cost,
        } = info;
        let bytes = p_len as u64 * 4;
        let src_at = off as u64 * 4;

        let mut slices = Vec::with_capacity(3);
        for src in [&b.dist, &b.cost, &b.via_penalty] {
            let mut enc = dev.create_command_encoder(&Default::default());
            enc.copy_buffer_to_buffer(src, src_at, &b.dist_rb, 0, bytes);
            queue.submit([enc.finish()]);
            slices.push(read(dev, &b.dist_rb, p_len, |s| s.to_vec()).await?);
        }
        let via_penalty = slices.pop().unwrap();
        let cost = slices.pop().unwrap();
        let dist = slices.pop().unwrap();
        let wp = WindowProblem {
            x0,
            y0,
            w,
            h,
            nl: base.nl,
            nx: base.nx,
            ny: base.ny,
            cost,
            via_penalty,
            dir_extra: dir_extra.to_vec(),
            via_cost,
            diagonal: base.diagonal,
            diag_extra: base.diag_extra.clone(),
            bend_cost: 0,
            sources: Vec::new(),
            targets: Vec::new(),
            min_step: 0,
            no_target: false,
        };
        let local_t = wp.local(best_g).expect("winning target is inside window");
        Ok(wp.backtrace(&dist, local_t))
    }
}

struct FallbackInfo {
    off: u32,
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    p_len: u32,
    via_cost: u32,
}

/// First limit on `f = g + h` of a search: the estimate from the best source plus a third and
/// some room for a via. Not a bound on the true cost, so a search that finds nothing below it
/// has to run again without. `INF` where the limit would hardly exclude anything.
fn initial_cap(
    bound: Option<&WindowBound>,
    local_sources: &[u32],
    w: u32,
    h: u32,
    plane: u32,
    via_cost: u32,
    allow_cap: bool,
) -> u32 {
    let Some(b) = bound.filter(|_| allow_cap) else {
        return INF;
    };
    if b.unit == 0 {
        return INF;
    }
    let mut h_min = u32::MAX;
    for &s in local_sources {
        let (sl, sr) = (s / plane, s % plane);
        h_min = h_min.min(b.h(sr % w, sr / w, sl));
    }
    if h_min == u32::MAX {
        return INF;
    }
    let slack = via_cost.saturating_add(200).clamp(300, 1200);
    let cap = h_min.saturating_add(h_min / 3).saturating_add(slack);
    if cap / b.unit >= w.saturating_add(h) {
        return INF;
    }
    cap
}

fn fold_2d(items: u32, per: u32, max_dim: u32) -> (u32, u32, u32) {
    let groups = items.div_ceil(per).max(1);
    let wx = groups.min(max_dim);
    (
        wx,
        groups.div_ceil(wx),
        if per == 1 { wx } else { wx * per },
    )
}

fn pack_bound(
    bound: Option<&WindowBound>,
    local_targets: &[u32],
    extra_start: u32,
    extras: &mut Vec<[u32; 4]>,
    target_vecs: &mut Vec<[u32; 4]>,
) -> (u32, u32, u32, u32, Option<(u32, u32)>) {
    let Some(b) = bound else {
        return (0, 0, 0, 0, None);
    };
    let n_boxes = b.boxes.len() as u32;
    let boxes_start = extras.len() as u32;
    extras.extend_from_slice(&b.boxes);
    for (l, ways_l) in b.ways.iter().enumerate() {
        let ways_start = extras.len() as u32;
        let n_ways = ways_l.len() as u32;
        debug_assert!(ways_start < (1 << 24) && n_ways < 256);
        for &([eh, ev], ref vias) in ways_l {
            extras.push([eh, ev, 0, 0]);
            for chunk in vias.chunks(4) {
                let mut v = [0u32; 4];
                v[..chunk.len()].copy_from_slice(chunk);
                extras.push(v);
            }
        }
        extras[extra_start as usize + l][3] = ways_start | (n_ways << 24);
    }
    let start_vec = target_vecs.len() as u32;
    for chunk in local_targets.chunks(4) {
        let mut v = [0u32; 4];
        v[..chunk.len()].copy_from_slice(chunk);
        target_vecs.push(v);
    }
    (
        n_boxes,
        b.unit,
        b.diag_unit,
        boxes_start,
        Some((start_vec, local_targets.len() as u32)),
    )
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
