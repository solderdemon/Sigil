use bytemuck::{Pod, Zeroable};
use sigil_router::{
    DistanceField, GridProblem, INF, RouteError, RoutingGrid, WaveRequest, WavefrontSolver,
    WindowProblem,
};
use tracing::{debug, info};
use wgpu::util::DeviceExt;

const WORKGROUP: u32 = 256;
/// Relaxation dispatches per submit before we read the `changed` flag back.
const ITERS_PER_BATCH: u32 = 64;

#[derive(Debug, thiserror::Error)]
pub enum GpuError {
    #[error("no suitable GPU adapter: {0}")]
    NoAdapter(String),
    #[error("device request failed: {0}")]
    Device(String),
    #[error("buffer readback failed: {0}")]
    Readback(String),
}

impl From<GpuError> for RouteError {
    fn from(e: GpuError) -> Self {
        RouteError::Backend(e.to_string())
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    nx: u32,
    ny: u32,
    nl: u32,
    net: u32,
    via_cost: u32,
    stride: u32,
    /// Search window (inclusive cell box; the whole grid when the request has none).
    win: [u32; 4],
    diagonal: u32,
    _pad: u32,
}

pub struct GpuSolver {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    sweep: crate::sweep::SweepKernel,
    adapter_info: wgpu::AdapterInfo,
    /// Route with batched sweeps (`solve_batch`, ADR-0002) instead of one Bellman-Ford
    /// field per search. Same routing either way. Default: true.
    pub batched: bool,
    pub batch_stats: crate::BatchStats,
}

impl GpuSolver {
    /// Pick the high-performance adapter and compile the shader.
    pub async fn new() -> Result<Self, GpuError> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            })
            .await
            .map_err(|e| GpuError::NoAdapter(e.to_string()))?;
        let adapter_info = adapter.get_info();
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("sigil"),
                required_limits: adapter.limits(),
                ..Default::default()
            })
            .await
            .map_err(|e| GpuError::Device(e.to_string()))?;

        let module = device.create_shader_module(wgpu::include_wgsl!("shaders/wavefront.wgsl"));
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("wavefront relax"),
            layout: None,
            module: &module,
            entry_point: Some("relax_step"),
            compilation_options: Default::default(),
            cache: None,
        });
        info!(adapter = %adapter_info.name, backend = ?adapter_info.backend, "GPU solver ready");
        let sweep = crate::sweep::SweepKernel::new(&device);
        Ok(Self {
            device,
            queue,
            pipeline,
            sweep,
            adapter_info,
            batched: true,
            batch_stats: Default::default(),
        })
    }

    pub fn adapter_info(&self) -> &wgpu::AdapterInfo {
        &self.adapter_info
    }

    pub(crate) async fn read_u32s(&self, buf: &wgpu::Buffer) -> Result<Vec<u32>, GpuError> {
        let (tx, rx) = futures_channel::oneshot::channel();
        buf.map_async(wgpu::MapMode::Read, .., move |r| {
            let _ = tx.send(r);
        });
        // Native: drive the callback. WebGPU: no-op, the browser event loop does it.
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        rx.await
            .map_err(|_| GpuError::Readback("callback dropped".into()))?
            .map_err(|e| GpuError::Readback(e.to_string()))?;
        let data = bytemuck::cast_slice::<u8, u32>(
            &buf.get_mapped_range(..)
                .map_err(|e| GpuError::Readback(e.to_string()))?,
        )
        .to_vec();
        buf.unmap();
        Ok(data)
    }

    async fn solve_inner(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
    ) -> Result<DistanceField, GpuError> {
        let n = grid.len() as u32;
        let dev = &self.device;

        let mut init = vec![INF; grid.len()];
        for &s in &req.sources {
            if grid.passable(s, req.net) && req.in_window(grid, s) {
                init[s as usize] = 0;
            }
        }

        let groups = n.div_ceil(WORKGROUP);
        let max_dim = dev.limits().max_compute_workgroups_per_dimension;
        let wx = groups.min(max_dim);
        let wy = groups.div_ceil(wx);
        let params = Params {
            nx: grid.nx,
            ny: grid.ny,
            nl: grid.nl,
            net: req.net,
            via_cost: req.via_cost,
            stride: wx * WORKGROUP,
            win: {
                let (x0, y0, x1, y1) = req.window.unwrap_or((0, 0, grid.nx - 1, grid.ny - 1));
                [x0, y0, x1, y1]
            },
            diagonal: u32::from(grid.diagonal),
            _pad: 0,
        };

        let storage = |label, data: &[u32], extra| {
            dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytemuck::cast_slice(data),
                usage: wgpu::BufferUsages::STORAGE | extra,
            })
        };
        let params_buf = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("params"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let cost_buf = storage("cost", &grid.cost, wgpu::BufferUsages::empty());
        let owner_buf = storage("owner", &grid.owner, wgpu::BufferUsages::empty());
        let via_pen_buf = storage(
            "via_penalty",
            &grid.via_penalty,
            wgpu::BufferUsages::empty(),
        );
        let dir_buf = storage("dir_extra", &grid.dir_extra, wgpu::BufferUsages::empty());
        let diag_buf = storage("diag_extra", &grid.diag_extra, wgpu::BufferUsages::empty());
        let dist_buf = storage("dist", &init, wgpu::BufferUsages::COPY_SRC);
        let flag_buf = storage(
            "changed",
            &[0],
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
        let flag_rb = readback("changed readback", 4);
        let dist_rb = readback("dist readback", n as u64 * 4);

        let bind_group = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("wavefront"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: cost_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: owner_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: dist_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: flag_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: via_pen_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: dir_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: diag_buf.as_entire_binding(),
                },
            ],
        });

        // Bellman-Ford needs at most `n` rounds; in practice ~path length.
        let mut iterations = 0u32;
        loop {
            self.queue
                .write_buffer(&flag_buf, 0, bytemuck::bytes_of(&0u32));
            let mut enc = dev.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &bind_group, &[]);
                for _ in 0..ITERS_PER_BATCH {
                    pass.dispatch_workgroups(wx, wy, 1);
                }
            }
            enc.copy_buffer_to_buffer(&flag_buf, 0, &flag_rb, 0, 4);
            self.queue.submit([enc.finish()]);
            iterations += ITERS_PER_BATCH;

            let changed = self.read_u32s(&flag_rb).await?[0];
            if changed == 0 || iterations >= n.saturating_add(ITERS_PER_BATCH) {
                break;
            }
        }
        debug!(iterations, cells = n, "GPU wavefront converged");

        let mut enc = dev.create_command_encoder(&Default::default());
        enc.copy_buffer_to_buffer(&dist_buf, 0, &dist_rb, 0, n as u64 * 4);
        self.queue.submit([enc.finish()]);
        Ok(DistanceField::new(self.read_u32s(&dist_rb).await?))
    }
}

impl Drop for GpuSolver {
    fn drop(&mut self) {
        if self.batch_stats.batches > 0 {
            info!(stats = ?self.batch_stats, "batched GPU sweeps");
        }
    }
}

impl WavefrontSolver for GpuSolver {
    fn name(&self) -> &str {
        if self.batched {
            "gpu-batched-sweep"
        } else {
            "gpu-bellman-ford"
        }
    }

    fn batched(&self) -> bool {
        self.batched
    }

    async fn solve_batch(
        &mut self,
        problems: &[WindowProblem],
    ) -> Result<Vec<Vec<u32>>, RouteError> {
        if problems.iter().any(|p| p.bend_cost > 0) {
            return Err(sigil_router::sweep::no_bends());
        }
        let mut stats = std::mem::take(&mut self.batch_stats);
        let out = self
            .sweep
            .solve(&self.device, &self.queue, problems, &mut stats)
            .await;
        self.batch_stats = stats;
        Ok(out?)
    }

    async fn solve_grid_paths(
        &mut self,
        base: &RoutingGrid,
        epochs: (u64, u64),
        problems: &[GridProblem],
    ) -> Result<Vec<sigil_router::GridPath>, RouteError> {
        if base.bend_cost > 0 {
            return Err(sigil_router::sweep::no_bends());
        }
        let mut stats = std::mem::take(&mut self.batch_stats);
        let out = self
            .sweep
            .solve_grid_paths(
                &self.device,
                &self.queue,
                base,
                epochs,
                problems,
                &mut stats,
            )
            .await;
        self.batch_stats = stats;
        Ok(out?)
    }

    async fn solve(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
    ) -> Result<DistanceField, RouteError> {
        if grid.bend_cost > 0 {
            return Err(sigil_router::sweep::no_bends());
        }
        Ok(self.solve_inner(grid, req).await?)
    }
}
