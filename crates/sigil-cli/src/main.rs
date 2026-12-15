//! `sigil` — scriptable entry point. Everything the desktop app can do should be doable here.

use std::{collections::BTreeMap, path::PathBuf, time::Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use sigil_core::{
    Board, LayerKind,
    drc::{self, DrcReport, IssueKind, ItemKind},
    mm,
    quality::{self, Thresholds},
    to_mm,
};
use sigil_io::Format;
use sigil_router::{CpuSolver, RouteOptions, RouteResult, Router, SweepSolver};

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
        /// Output file: `.ses` (Specctra session, import into KiCad) or `.json` (Sigil).
        /// Default: <input>.ses for DSN input, <input>.routed.json otherwise.
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[command(flatten)]
        args: RouteArgs,
    },
    /// Print a summary of a board file.
    Info {
        input: PathBuf,
        /// Also load routes from a Specctra session (e.g. a Freerouting result) and report them.
        #[arg(long)]
        ses: Option<PathBuf>,
    },
    /// Check clearances (on the real copper shapes) and connectivity.
    Drc {
        input: PathBuf,
        /// Load routes from a Specctra session first (e.g. a Freerouting or Sigil result).
        #[arg(long)]
        ses: Option<PathBuf>,
        /// How many violations to list.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Route a board and print stage timings and quality metrics as JSON (stdout).
    Bench {
        input: PathBuf,
        #[command(flatten)]
        args: RouteArgs,
        /// Reference session (e.g. Freerouting's) measured with the same metrics and DRC.
        #[arg(long)]
        reference: Option<PathBuf>,
        /// Quality gate: max `vias / reference vias` (needs --reference).
        #[arg(long, default_value_t = Thresholds::default().max_vias_ratio)]
        max_vias_ratio: f64,
        /// Quality gate: max `length / reference length` (needs --reference).
        #[arg(long, default_value_t = Thresholds::default().max_length_ratio)]
        max_length_ratio: f64,
        /// Exit with status 1 if the result is not DRC-clean or fails the quality gate.
        #[arg(long)]
        strict: bool,
    },
    /// Show which GPU adapter Sigil would use.
    GpuInfo,
}

/// Routing options shared by `route` and `bench`.
#[derive(Args)]
struct RouteArgs {
    #[arg(short, long, value_enum, default_value_t = Backend::Auto)]
    backend: Backend,
    /// Grid pitch in mm (default: derived from design rules).
    #[arg(long)]
    pitch_mm: Option<f64>,
    /// Layer-change cost in grid cells.
    #[arg(long, default_value_t = RouteOptions::default().via_cost)]
    via_cost: u32,
    /// Layer-change cost in grid cells for nets with a plane layer.
    #[arg(long, default_value_t = RouteOptions::default().plane_via_cost)]
    plane_via_cost: u32,
    /// Extra cost (in grid cells) of a step on an inner signal layer that zones fill; their
    /// nets are connected to them there. 0 = a signal layer like any other.
    #[arg(long, default_value_t = RouteOptions::default().zone_track_cost)]
    zone_track_cost: f32,
    /// Extra cost (in grid cells) of a via in a small SMD pad.
    #[arg(long, default_value_t = RouteOptions::default().via_in_pad_cost)]
    via_in_pad_cost: u32,
    /// Extra cost (in grid cells) of a via that takes a thermal spoke from a pad.
    #[arg(long, default_value_t = RouteOptions::default().via_at_spoke_cost)]
    via_at_spoke_cost: u32,
    /// Do not give pads that are left with too few thermal spokes new ones.
    #[arg(long)]
    no_add_spokes: bool,
    /// Treat this layer as a power / ground plane: no tracks on it, and its zones connect
    /// their nets. For boards whose plane layers are marked `signal`. Repeatable.
    #[arg(long, value_name = "LAYER")]
    plane_layer: Vec<String>,
    /// Clearance of the planes (zones) in mm; a DSN does not say it. Default: KiCad's.
    #[arg(long)]
    plane_clearance_mm: Option<f64>,
    /// Gap between a plane (zone) and pads of its own net, bridged by thermal spokes, in mm;
    /// a DSN does not say it. Default: KiCad's.
    #[arg(long)]
    thermal_gap_mm: Option<f64>,
    /// Copper-to-edge clearance in mm; a DSN does not say it, so give the board's own rule
    /// here (KiCad: Board Setup > Constraints).
    #[arg(long)]
    edge_clearance_mm: Option<f64>,
    /// PathFinder iteration budget.
    #[arg(long, default_value_t = RouteOptions::default().max_iterations)]
    max_iterations: u32,
    /// Stop earlier after this many iterations without a new low of nets in conflict.
    #[arg(long, default_value_t = RouteOptions::default().stall_iterations)]
    stall_iterations: u32,
    /// Extra cost (in grid cells) of a step against a layer's preferred direction.
    #[arg(long, default_value_t = RouteOptions::default().wrong_way_cost)]
    wrong_way_cost: f32,
    /// Via clean-up passes after convergence (0 = off).
    #[arg(long, default_value_t = RouteOptions::default().cleanup_passes)]
    cleanup_passes: u32,
    /// Passes of moves that push other nets aside: to place connections that were given up
    /// and in the clean-up (0 = off).
    #[arg(long, default_value_t = RouteOptions::default().push_passes)]
    push_passes: u32,
    /// Narrowest track (mm) that may leave a pad when the default width does not fit between
    /// the pads around it. Off by default: check the minimum track width of your board rules.
    #[arg(long)]
    neck_width_mm: Option<f64>,
    /// Layer-change cost (in grid cells) during via clean-up.
    #[arg(long, default_value_t = RouteOptions::default().cleanup_via_cost)]
    cleanup_via_cost: u32,
    /// Nets routed per congestion snapshot (1 = sequential PathFinder; ADR-0002).
    #[arg(long, default_value_t = RouteOptions::default().batch)]
    batch: u32,
    /// Batches only of nets with disjoint boxes, instead of keeping apart only nets that
    /// conflicted with each other.
    #[arg(long)]
    no_batch_overlap: bool,
    /// Search window: margin in cells around a net's tree and terminals, grown by the
    /// same amount while the net stays in conflict (default: whole grid; ADR-0002).
    #[arg(long)]
    window_margin: Option<u32>,
    /// With --window-margin: window around one connection, not the whole net.
    #[arg(long)]
    connection_window: bool,
    /// Upper bound (cells) for a window margin grown by conflicts.
    #[arg(long)]
    window_max_margin: Option<u32>,
    /// Route every 2-pin connection of a net at once (MST between pads) instead of
    /// growing a tree one connection at a time (ADR-0002).
    #[arg(long)]
    connections: bool,
    /// 45° moves (8-neighbourhood in the plane). CPU backends only for now.
    #[arg(long)]
    diagonal: bool,
    /// Extra cost of a 45° step, in free cells.
    #[arg(long, default_value_t = RouteOptions::default().diagonal_cost)]
    diagonal_cost: f32,
    /// Cost of a 90° bend, in free cells (45° costs half). CPU backend only.
    #[arg(long, default_value_t = RouteOptions::default().bend_cost)]
    bend_cost: f32,
    /// Clean-up takes fewer vias only, not a shorter path with as many vias.
    #[arg(long)]
    no_cleanup_length: bool,
    /// PathFinder: initial weight of present congestion.
    #[arg(long, default_value_t = RouteOptions::default().present_factor)]
    present_factor: f32,
    /// PathFinder: growth of the present-congestion weight per iteration.
    #[arg(long, default_value_t = RouteOptions::default().present_growth)]
    present_growth: f32,
    /// PathFinder: upper bound of the present-congestion weight.
    #[arg(long, default_value_t = RouteOptions::default().present_max)]
    present_max: f32,
    /// PathFinder: history added to a conflicted cell per iteration.
    #[arg(long, default_value_t = RouteOptions::default().history_factor)]
    history_factor: f32,
    /// Skip the post-pass that cuts 45° corners and straightens staircases.
    #[arg(long)]
    no_smooth: bool,
    /// Variation of the net order (0 = default order).
    #[arg(long, default_value_t = 0)]
    seed: u64,
    /// Optimise by restarts: route this many times with different net orders (and, on
    /// the CPU, with and without a bend cost) and keep the best DRC-clean result. More
    /// attempts = better result for more time. `--backend auto` uses the CPU here.
    #[arg(short, long, default_value_t = 1)]
    attempts: usize,
    /// Attempts run in parallel on the CPU (default: all cores).
    #[arg(short, long)]
    jobs: Option<usize>,
    /// Threads of one CPU route: with `--batch > 1` the nets of a batch are routed in
    /// parallel, with exactly the result of one thread (ADR-0006). Default: all cores
    /// for a single attempt, 1 per attempt with `--attempts`.
    #[arg(short, long)]
    threads: Option<usize>,
}

impl RouteArgs {
    fn options(&self) -> RouteOptions {
        RouteOptions {
            pitch: self.pitch_mm.map(mm),
            via_cost: self.via_cost,
            plane_via_cost: self.plane_via_cost,
            zone_track_cost: self.zone_track_cost,
            via_in_pad_cost: self.via_in_pad_cost,
            via_at_spoke_cost: self.via_at_spoke_cost,
            add_spokes: !self.no_add_spokes,
            max_iterations: self.max_iterations,
            stall_iterations: self.stall_iterations,
            wrong_way_cost: self.wrong_way_cost,
            cleanup_passes: self.cleanup_passes,
            push_passes: self.push_passes,
            neck_width: self.neck_width_mm.map(sigil_core::mm),
            cleanup_via_cost: self.cleanup_via_cost,
            batch: self.batch,
            batch_overlap: !self.no_batch_overlap,
            window_margin: self.window_margin,
            connection_window: self.connection_window,
            window_max_margin: self.window_max_margin,
            connections: self.connections,
            diagonal: self.diagonal,
            diagonal_cost: self.diagonal_cost,
            bend_cost: self.bend_cost,
            seed: self.seed,
            smooth: !self.no_smooth,
            cleanup_length: !self.no_cleanup_length,
            present_factor: self.present_factor,
            present_growth: self.present_growth,
            present_max: self.present_max,
            history_factor: self.history_factor,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Backend {
    /// The fastest backend: the CPU today (multi-threaded A*; the GPU path is slower).
    Auto,
    Cpu,
    Gpu,
    /// CPU reference of the batched GPU path (ADR-0002): lockstep batches, sweeps.
    Sweep,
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
            args,
        } => {
            let t = Instant::now();
            let Routed {
                board, res, report, ..
            } = route_best(load(&input)?, &args)?;
            let length = sigil_core::board::tracks_length(&res.tracks);
            eprintln!(
                "routed {}/{} nets ({} in conflict), {} tracks, {} vias, {:.1} mm, {} iterations, {} expansions in {:.2?}",
                res.routed.len(),
                res.routed.len() + res.failed.len(),
                res.conflicts,
                res.tracks.len(),
                res.vias.len(),
                sigil_core::to_mm(length),
                res.iterations,
                res.expansions,
                t.elapsed()
            );
            eprintln!("{}", drc_summary(&report));
            if !res.failed.is_empty() {
                let names: Vec<&str> = res
                    .failed
                    .iter()
                    .filter_map(|&n| board.net(n))
                    .map(|n| n.name.as_str())
                    .collect();
                eprintln!("unrouted nets: {}", names.join(" "));
            }
            let is_dsn = input.extension().is_some_and(|e| e == "dsn");
            let out = output.unwrap_or_else(|| {
                input.with_extension(if is_dsn { "ses" } else { "routed.json" })
            });
            let text = if out.extension().is_some_and(|e| e == "ses") {
                sigil_io::specctra::to_ses(&board)
            } else {
                sigil_io::json::to_string(&board)?
            };
            std::fs::write(&out, text).with_context(|| format!("writing {}", out.display()))?;
            eprintln!("wrote {}", out.display());
        }
        Cmd::Info { input, ses } => {
            let mut b = load(&input)?;
            if let Some(ses) = ses {
                apply_ses(&mut b, &ses)?;
            }
            let multi_pin = b
                .nets
                .iter()
                .filter(|n| b.pads_of(n.id).count() >= 2)
                .count();
            println!(
                "{}: outline {:.2} x {:.2} mm, {} layers, {} nets ({} with 2+ pads), {} pads",
                b.name,
                sigil_core::to_mm(b.outline.width()),
                sigil_core::to_mm(b.outline.height()),
                b.layers.len(),
                b.nets.len(),
                multi_pin,
                b.pads.len(),
            );
            println!(
                "copper: {} tracks, {} vias, {:.1} mm total length",
                b.tracks.len(),
                b.vias.len(),
                sigil_core::to_mm(b.track_length())
            );
        }
        Cmd::Drc { input, ses, limit } => {
            let mut b = load(&input)?;
            if let Some(ses) = ses {
                apply_ses(&mut b, &ses)?;
            }
            let t = Instant::now();
            let report = drc::check(&b);
            println!("{} ({:.2?})", drc_summary(&report), t.elapsed());
            let net_name = |n: Option<sigil_core::NetId>| {
                n.and_then(|n| b.net(n))
                    .map_or("<no net>", |n| n.name.as_str())
                    .to_string()
            };
            for v in report.violations.iter().take(limit) {
                println!(
                    "  {:?}-{:?} on {} at ({:.3}, {:.3}) mm: {} / {}, gap {:.4} mm < {:.4} mm",
                    v.kinds.0,
                    v.kinds.1,
                    b.layers
                        .get(v.layer.0 as usize)
                        .map_or("?", |l| l.name.as_str()),
                    to_mm(v.at.x),
                    to_mm(v.at.y),
                    net_name(v.nets.0),
                    net_name(v.nets.1),
                    to_mm(v.gap),
                    to_mm(v.required),
                );
            }
            if report.violations.len() > limit {
                println!("  … {} more", report.violations.len() - limit);
            }
            for i in report.issues.iter().take(limit) {
                println!(
                    "  {} {:?}{} at ({:.3}, {:.3}) mm: {}{}",
                    if i.kind.is_error() {
                        "error"
                    } else {
                        "warning"
                    },
                    i.kind,
                    i.layer
                        .and_then(|l| b.layers.get(l.0 as usize))
                        .map_or(String::new(), |l| format!(" on {}", l.name)),
                    to_mm(i.at.x),
                    to_mm(i.at.y),
                    net_name(i.net),
                    match i.kind {
                        IssueKind::AcuteAngle => format!(", {:.1}°", i.measured as f64 / 1000.0),
                        IssueKind::EdgeClearance
                        | IssueKind::Keepout
                        | IssueKind::HoleSpacing
                        | IssueKind::AnnularRing => format!(
                            ", {:.4} mm < {:.4} mm",
                            to_mm(i.measured),
                            to_mm(i.required)
                        ),
                        _ => String::new(),
                    },
                );
            }
            if report.issues.len() > limit {
                println!("  … {} more issues", report.issues.len() - limit);
            }
            if !report.incomplete_nets.is_empty() {
                let names: Vec<String> = report
                    .incomplete_nets
                    .iter()
                    .map(|&n| net_name(Some(n)))
                    .collect();
                println!("incomplete nets: {}", names.join(" "));
            }
        }
        Cmd::Bench {
            input,
            args,
            reference,
            max_vias_ratio,
            max_length_ratio,
            strict,
        } => {
            let total = Instant::now();
            let t = Instant::now();
            let board = load(&input)?;
            let load_s = t.elapsed().as_secs_f64();
            let pristine = board.clone();
            let t = Instant::now();
            let Routed {
                board,
                res,
                report,
                drc_s,
                attempts,
            } = route_best(board, &args)?;
            let route_s = t.elapsed().as_secs_f64() - drc_s;
            let backend = args.backend;
            let mut out = json!({
                "board": input.display().to_string(),
                "backend": format!("{backend:?}").to_lowercase(),
                "seconds": {
                    "load": load_s,
                    "route": route_s,
                    "drc": drc_s,
                    "total": total.elapsed().as_secs_f64(),
                },
                "router": {
                    "nets_routed": res.routed.len(),
                    "nets_failed": res.failed.len(),
                    "grid_conflicts": res.conflicts,
                    "iterations": res.iterations,
                    "expansions": res.expansions,
                    "batches": res.batches,
                    "window_fallbacks": res.window_fallbacks,
                    "parallel_nets": res.parallel_nets,
                    // Mean PathFinder search window as a share of the grid (ADR-0002).
                    "pf_window_share": res.pf_window_cells as f64
                        / (res.pf_searches.max(1) as f64 * res.grid_cells.max(1) as f64),
                    "sweep": res.sweep.as_ref().map(|s| json!({
                        "solves": s.solves,
                        "mean_rounds": s.mean_rounds(),
                        "max_rounds": s.max_rounds,
                        "window_fraction": s.window_fraction(),
                    })),
                },
                // What was wrong before routing (boards can come with copper): not the
                // router's doing.
                "input": metrics(&pristine, &drc::check(&pristine)),
                "result": metrics(&board, &report),
            });
            if args.attempts > 1 {
                out["attempts"] = json!(attempts);
            }
            let result = quality::measure(&board, &report);
            let mut failures = Vec::new();
            if let Some(r) = reference {
                let mut b = pristine;
                apply_ses(&mut b, &r)?;
                let ref_report = drc::check(&b);
                let limits = Thresholds {
                    max_vias_ratio,
                    max_length_ratio,
                };
                let cmp = quality::compare(&result, &quality::measure(&b, &ref_report), limits);
                failures.clone_from(&cmp.failures);
                out["reference"] = json!({
                    "ses": r.display().to_string(),
                    "result": metrics(&b, &ref_report),
                });
                out["quality"] = json!({
                    "score": cmp.score.map(round3),
                    "vias_ratio": cmp.vias_ratio.map(round3),
                    "length_ratio": cmp.length_ratio.map(round3),
                    "bends_ratio": cmp.bends_ratio.map(round3),
                    "limits": limits,
                    "pass": cmp.pass,
                    "failures": cmp.failures,
                });
            } else if !result.is_clean() {
                failures.push(drc_summary(&report));
            }
            println!("{}", serde_json::to_string_pretty(&out)?);
            if strict && !failures.is_empty() {
                bail!("quality gate failed: {}", failures.join("; "));
            }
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

fn apply_ses(board: &mut Board, ses: &PathBuf) -> Result<()> {
    let src = std::fs::read_to_string(ses).with_context(|| format!("reading {}", ses.display()))?;
    sigil_io::specctra::apply_ses(board, &src)?;
    Ok(())
}

fn drc_summary(r: &DrcReport) -> String {
    format!(
        "DRC: {} violations ({} shorts), {} unconnected in {} nets, {} errors, {} warnings",
        r.violations.len(),
        r.shorts(),
        r.unconnected,
        r.incomplete_nets.len(),
        r.errors(),
        r.warnings()
    )
}

fn kind_name(k: ItemKind) -> &'static str {
    match k {
        ItemKind::Track => "track",
        ItemKind::Via => "via",
        ItemKind::Pad => "pad",
    }
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Quality metrics of the copper on `board`, comparable between routers.
fn metrics(board: &Board, r: &DrcReport) -> Value {
    let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
    for v in &r.violations {
        *by_kind
            .entry(format!("{}-{}", kind_name(v.kinds.0), kind_name(v.kinds.1)))
            .or_default() += 1;
    }
    let mut issues_by_kind: BTreeMap<String, usize> = BTreeMap::new();
    for i in &r.issues {
        *issues_by_kind.entry(format!("{:?}", i.kind)).or_default() += 1;
    }
    let m = quality::measure(board, r);
    let zones = board.zone_layers();
    let on_zones: Vec<_> = (board.tracks.iter())
        .filter(|t| zones.contains(&t.layer))
        .cloned()
        .collect();
    json!({
        "tracks": m.tracks,
        "vias": m.vias,
        "length_mm": (to_mm(m.length) * 10.0).round() / 10.0,
        "diagonal_length_mm": (to_mm(m.diagonal_length) * 10.0).round() / 10.0,
        // Tracks that cut the zones of inner layers ([`Board::zone_layers`]).
        "zone_tracks_mm": (to_mm(sigil_core::board::tracks_length(&on_zones)) * 10.0).round() / 10.0,
        "bends": m.bends,
        "splits": m.splits,
        "unconnected": m.unconnected,
        "incomplete_nets": m.incomplete_nets,
        "drc_violations": m.drc_violations,
        "drc_shorts": m.drc_shorts,
        "drc_by_kind": by_kind,
        "drc_errors": m.drc_errors,
        "drc_warnings": m.drc_warnings,
        "issues_by_kind": issues_by_kind,
    })
}

/// Scoped threads for the router's speculative PathFinder.
struct Threads(usize);

impl sigil_router::parallel::Executor for Threads {
    fn threads(&self) -> usize {
        self.0
    }

    fn run<'a>(&self, tasks: Vec<Box<dyn FnOnce() + Send + 'a>>) {
        std::thread::scope(|s| {
            for t in tasks {
                s.spawn(t);
            }
        });
    }
}

async fn route(
    board: &Board,
    backend: Backend,
    options: RouteOptions,
    threads: usize,
) -> Result<RouteResult> {
    if matches!(backend, Backend::Sweep) {
        let solver = SweepSolver {
            batched: true,
            ..Default::default()
        };
        return Ok(Router::new(solver, options).route(board).await?);
    }
    #[cfg(feature = "gpu")]
    if matches!(backend, Backend::Gpu) {
        let gpu = sigil_gpu::GpuSolver::new().await?;
        return Ok(Router::new(gpu, options).route(board).await?);
    }
    #[cfg(not(feature = "gpu"))]
    if matches!(backend, Backend::Gpu) {
        bail!("built without the `gpu` feature");
    }
    Ok(Router::new(CpuSolver::default(), options)
        .with_executor(std::sync::Arc::new(Threads(threads)))
        .route(board)
        .await?)
}

/// A routed board: the copper applied, its DRC report, and (with `--attempts`) one summary
/// per attempt.
struct Routed {
    board: Board,
    res: RouteResult,
    report: DrcReport,
    /// Seconds of the DRC of this result (with several attempts, the other attempts'
    /// DRC runs count as routing time: they are part of choosing the best).
    drc_s: f64,
    attempts: Vec<Value>,
}

/// Route `board` with `args`; with `--attempts N > 1`, N independent attempts
/// ([`sigil_router::optimize::variants`]) run on CPU threads (`--jobs`) and the best one by
/// [`quality::best`] wins. GPU attempts run one after another (one device).
fn route_best(mut board: Board, args: &RouteArgs) -> Result<Routed> {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    for name in &args.plane_layer {
        let Some(layer) = board.layers.iter_mut().find(|l| l.name == *name) else {
            bail!("--plane-layer: no layer {name}");
        };
        layer.kind = LayerKind::Plane;
    }
    if let Some(c) = args.plane_clearance_mm {
        board.rules.plane_clearance = mm(c);
    }
    if let Some(c) = args.thermal_gap_mm {
        board.rules.thermal_gap = mm(c);
    }
    if let Some(c) = args.edge_clearance_mm {
        if !(c >= 0.0 && c.is_finite()) {
            bail!("--edge-clearance-mm must be 0 or more");
        }
        board.rules.edge_clearance = mm(c);
    }
    let n = args.attempts.max(1);
    let backend = match args.backend {
        // The CPU is faster today: z80 2.2 s vs 34 s on the GPU, m68k 9.6 s vs 203 s
        // (2026-12-14). The GPU path stays for development (`-b gpu`).
        Backend::Auto => Backend::Cpu,
        b => b,
    };
    let cpu = matches!(backend, Backend::Cpu);
    let variants = sigil_router::optimize::variants(&args.options(), n, cpu);
    let jobs = if cpu || matches!(backend, Backend::Sweep) {
        args.jobs
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |p| p.get()))
            .clamp(1, n)
    } else {
        1
    };
    let cores = std::thread::available_parallelism().map_or(1, |p| p.get());
    let threads = args.threads.unwrap_or(if n > 1 { 1 } else { cores }).max(1);
    let attempt = |i: usize| -> Result<Routed> {
        let t = Instant::now();
        let res = pollster::block_on(route(&board, backend, variants[i].clone(), threads))?;
        let route_s = t.elapsed().as_secs_f64();
        let mut b = board.clone();
        res.apply(&mut b);
        let t = Instant::now();
        let report = drc::check(&b);
        let drc_s = t.elapsed().as_secs_f64();
        let m = quality::measure(&b, &report);
        if n > 1 {
            eprintln!(
                "attempt {i}: seed {}, via cost {}, bend cost {}: {} vias, {:.1} mm, {} bends, {} ({route_s:.1} s)",
                variants[i].seed,
                variants[i].via_cost,
                variants[i].bend_cost,
                m.vias,
                to_mm(m.length),
                m.bends,
                drc_summary(&report),
            );
        }
        let summary = json!({
            "seed": variants[i].seed,
            "via_cost": variants[i].via_cost,
            "bend_cost": variants[i].bend_cost,
            "seconds": round3(route_s),
            "vias": m.vias,
            "length_mm": round3(to_mm(m.length)),
            "bends": m.bends,
            "clean": m.is_clean(),
        });
        Ok(Routed {
            board: b,
            res,
            report,
            drc_s,
            attempts: vec![summary],
        })
    };
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<Option<Result<Routed>>>> = Mutex::new((0..n).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    let r = attempt(i);
                    done.lock().unwrap()[i] = Some(r);
                }
            });
        }
    });
    let done: Vec<Routed> = done
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|r| r.expect("every attempt ran"))
        .collect::<Result<_>>()?;
    let metrics: Vec<_> = done
        .iter()
        .map(|r| quality::measure(&r.board, &r.report))
        .collect();
    let best = quality::best(&metrics).unwrap_or(0);
    let mut attempts: Vec<Value> = done.iter().map(|r| r.attempts[0].clone()).collect();
    if n > 1 {
        attempts[best]["best"] = json!(true);
        eprintln!("best: attempt {best}");
    }
    let win = done.into_iter().nth(best).expect("best is an index");
    Ok(Routed { attempts, ..win })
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
