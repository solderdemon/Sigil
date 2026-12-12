//! `sigil` — scriptable entry point. Everything the desktop app can do should be doable here.

use std::{path::PathBuf, time::Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use sigil_core::{Board, mm};
use sigil_io::Format;
use sigil_router::{CpuSolver, RouteOptions, RouteResult, Router};

#[derive(Parser)]
#[command(name = "sigil", version, about = "GPU-accelerated PCB autorouter")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Route a board and write the result.
    Route {
        input: PathBuf,
        /// Output file (Sigil JSON). Default: <input>.routed.json
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(short, long, value_enum, default_value_t = Backend::Auto)]
        backend: Backend,
        /// Grid pitch in mm (default: derived from design rules).
        #[arg(long)]
        pitch_mm: Option<f64>,
        /// Layer-change cost in grid cells.
        #[arg(long, default_value_t = 10)]
        via_cost: u32,
    },
    /// Print a summary of a board file.
    Info { input: PathBuf },
    /// Show which GPU adapter Sigil would use.
    GpuInfo,
}

#[derive(Clone, Copy, ValueEnum)]
enum Backend {
    /// GPU if available, else CPU.
    Auto,
    Cpu,
    Gpu,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    match Cli::parse().cmd {
        Cmd::Route {
            input,
            output,
            backend,
            pitch_mm,
            via_cost,
        } => {
            let mut board = load(&input)?;
            let options = RouteOptions {
                pitch: pitch_mm.map(mm),
                via_cost,
            };
            let t = Instant::now();
            let res = pollster::block_on(route(&board, backend, options))?;
            eprintln!(
                "routed {}/{} nets, {} tracks, {} vias, {} expansions in {:.2?}",
                res.routed.len(),
                res.routed.len() + res.failed.len(),
                res.tracks.len(),
                res.vias.len(),
                res.expansions,
                t.elapsed()
            );
            res.apply(&mut board);
            let out = output.unwrap_or_else(|| input.with_extension("routed.json"));
            std::fs::write(&out, sigil_io::json::to_string(&board)?)
                .with_context(|| format!("writing {}", out.display()))?;
            eprintln!("wrote {}", out.display());
        }
        Cmd::Info { input } => {
            let b = load(&input)?;
            println!(
                "outline {:.2} x {:.2} mm, {} layers, {} nets, {} pads, {} tracks, {} vias",
                sigil_core::to_mm(b.outline.width()),
                sigil_core::to_mm(b.outline.height()),
                b.layers.len(),
                b.nets.len(),
                b.pads.len(),
                b.tracks.len(),
                b.vias.len()
            );
        }
        Cmd::GpuInfo => gpu_info()?,
    }
    Ok(())
}

fn load(path: &PathBuf) -> Result<Board> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    let Some(format) = Format::from_extension(ext) else {
        bail!("unknown board format: .{ext}");
    };
    let src =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(sigil_io::load(format, &src)?)
}

async fn route(board: &Board, backend: Backend, options: RouteOptions) -> Result<RouteResult> {
    #[cfg(feature = "gpu")]
    if !matches!(backend, Backend::Cpu) {
        match sigil_gpu::GpuSolver::new().await {
            Ok(gpu) => return Ok(Router::new(gpu, options).route(board).await?),
            Err(e) if matches!(backend, Backend::Auto) => {
                tracing::warn!("GPU unavailable ({e}), falling back to CPU")
            }
            Err(e) => return Err(e.into()),
        }
    }
    #[cfg(not(feature = "gpu"))]
    if matches!(backend, Backend::Gpu) {
        bail!("built without the `gpu` feature");
    }
    Ok(Router::new(CpuSolver, options).route(board).await?)
}

fn gpu_info() -> Result<()> {
    #[cfg(feature = "gpu")]
    {
        let gpu = pollster::block_on(sigil_gpu::GpuSolver::new())?;
        let i = gpu.adapter_info();
        println!("{} ({:?}, {:?})", i.name, i.backend, i.device_type);
        Ok(())
    }
    #[cfg(not(feature = "gpu"))]
    bail!("built without the `gpu` feature")
}
