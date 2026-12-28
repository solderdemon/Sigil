//! `sigil` — scriptable entry point. Everything the desktop app can do should be doable here.

mod remote;

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    ops::ControlFlow,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use sigil_core::{
    Board, LayerKind, NetId, NetRole,
    drc::{self, DrcReport, IssueKind, ItemKind},
    intent, mm,
    quality::{self, Thresholds},
    to_mm,
};
use sigil_io::Format;
use sigil_router::{
    CpuSolver, RouteOptions, RouteResult, Router, Stage, SweepSolver, WavefrontSolver,
    optimize::{self, Attempt},
    parallel,
};

use remote::Remote;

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
        /// Output file: `.ses` (Specctra session), `.kicad_pcb` (when routing a `.kicad_pcb`),
        /// or `.json` (Sigil). Default: `<input>.ses` for DSN, `<input>.routed.kicad_pcb` for
        /// KiCad, `<input>.routed.json` otherwise.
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
        #[command(flatten)]
        rules: RuleArgs,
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
    /// Print what each net is for (JSON), guessed from the names: to correct, by hand or by a
    /// language model, and give back with `--intent FILE`.
    Intent { input: PathBuf },
    /// Show which GPU adapter Sigil would use.
    GpuInfo,
}

/// What a DSN does not say about the board. Give the same to `route` and `drc`.
#[derive(Args)]
struct RuleArgs {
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
    /// The board that the DSN was exported from. Takes from it (and from the `.kicad_pro` next to
    /// it) what a DSN does not say: clearances of single pads and footprints, room for the
    /// solder mask, drills, and the distance of copper to holes.
    #[arg(long, value_name = "FILE.kicad_pcb")]
    kicad_board: Option<PathBuf>,
}

impl RuleArgs {
    fn apply(&self, board: &mut Board) -> Result<()> {
        for name in &self.plane_layer {
            let Some(layer) = board.layers.iter_mut().find(|l| l.name == *name) else {
                bail!("--plane-layer: no layer {name}");
            };
            layer.kind = LayerKind::Plane;
        }
        if let Some(path) = &self.kicad_board {
            let kicad = load(path)?;
            let found = sigil_io::kicad::add_pad_rules(board, &kicad);
            if found == 0 {
                bail!(
                    "--kicad-board: no pad of {} is where the board has one",
                    path.display()
                );
            }
            tracing::info!(found, pads = board.pads.len(), "rules of pads read");
            let (ours, theirs) = (&mut board.rules, &kicad.rules);
            if !kicad.planes.is_empty() {
                ours.plane_clearance = theirs.plane_clearance;
                ours.thermal_gap = theirs.thermal_gap;
            }
            // Without a `.kicad_pro` next to it the board does not know them.
            if path.with_extension("kicad_pro").exists() {
                ours.hole_clearance = theirs.hole_clearance;
                ours.hole_to_hole = theirs.hole_to_hole;
                ours.min_track_width = theirs.min_track_width.or(ours.min_track_width);
                ours.edge_clearance = theirs.edge_clearance;
            }
        }
        let rules = &mut board.rules;
        for (option, value, rule) in [
            (
                "plane-clearance-mm",
                self.plane_clearance_mm,
                &mut rules.plane_clearance,
            ),
            (
                "thermal-gap-mm",
                self.thermal_gap_mm,
                &mut rules.thermal_gap,
            ),
            (
                "edge-clearance-mm",
                self.edge_clearance_mm,
                &mut rules.edge_clearance,
            ),
        ] {
            if let Some(c) = value {
                if !(c >= 0.0 && c.is_finite()) {
                    bail!("--{option} must be 0 or more");
                }
                *rule = mm(c);
            }
        }
        Ok(())
    }
}

/// Routing options shared by `route` and `bench`.
#[derive(Args)]
struct RouteArgs {
    #[arg(short, long, value_enum, default_value_t = Backend::Auto)]
    backend: Backend,
    /// Grid pitch in mm (default: derived from design rules, finer where that does not reach
    /// all pins).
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
    #[command(flatten)]
    rules: RuleArgs,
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
    /// Times to negotiate again when connections were given up to conflicts (0 = off)
    #[arg(long, default_value_t = RouteOptions::default().renegotiations)]
    renegotiations: u32,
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

    /// Tell the router what the nets are for, so that ground and power get wider tracks where
    /// there is room: `auto` = guessed from the net names, or a JSON file as `sigil intent`
    /// prints it. Off by default.
    #[arg(long, value_name = "auto|FILE")]
    intent: Option<String>,

    /// With --intent: do not lay differential pairs side by side
    #[arg(long)]
    no_pairs: bool,

    /// Do not move vias and T-junctions to where their tracks are shorter
    #[arg(long)]
    no_slide: bool,
    /// Variation of the net order (0 = default order).
    #[arg(long, default_value_t = 0)]
    seed: u64,
    /// Optimise by restarts: route this many times with different net orders (and, on
    /// the CPU, with and without a bend cost) and keep the best DRC-clean result. More
    /// attempts = better result for more time. `--backend auto` uses the CPU here.
    #[arg(short, long, default_value_t = 1)]
    attempts: usize,
    /// Attempts run in parallel on the CPU (default: all cores, or `cores / --threads`).
    #[arg(short, long)]
    jobs: Option<usize>,
    /// Threads of one CPU route: with `--batch > 1` the nets of a batch are routed in
    /// parallel, with exactly the result of one thread (ADR-0006). Default: `cores / --jobs`
    /// (at least 1), so restarts and per-attempt threads share the CPU without oversubscribing.
    #[arg(short, long)]
    threads: Option<usize>,
    /// Stop after this many seconds with what is routed by then: without faults, but with more
    /// vias than a full run, and incomplete if there was not enough time to connect everything.
    /// The result then depends on the speed of the computer.
    #[arg(long, value_name = "SECONDS", value_parser = seconds)]
    time_limit: Option<Duration>,
    /// Route only this net (again for more of them). Everything else on the board stays as it is, open
    /// connections included.
    #[arg(long = "net", value_name = "NAME")]
    nets: Vec<String>,
    /// Route only the open connections that end at these pads, besides those of `--net`: a JSON file
    /// with a list of `{"name": "U1-14", "net": "SDA", "at": [x, y]}`, in nm.
    #[arg(long, value_name = "FILE")]
    pads: Option<PathBuf>,
    /// For programs that run `sigil`: progress and the new copper as JSON on stdout, one object per
    /// line. A line on stdin, or its end, stops the route like `--time-limit` does.
    #[arg(long)]
    remote: bool,
}

/// A pad in the file of `--pads`.
#[derive(serde::Deserialize)]
struct SelectedPad {
    name: String,
    net: String,
    at: [i64; 2],
}

impl SelectedPad {
    /// Names are not unique, so the place decides; it may be rounded.
    fn find(&self, board: &Board) -> Option<usize> {
        let net = board.nets.iter().find(|n| n.name == self.net)?.id;
        let off = |i: usize| {
            let at = board.pads[i].at;
            (at.x - self.at[0]).abs().max((at.y - self.at[1]).abs())
        };
        let named = |i: usize| board.pads[i].name.as_deref() == Some(self.name.as_str());
        (0..board.pads.len())
            .filter(|&i| board.pads[i].net == Some(net) && off(i) <= 1_000)
            .min_by_key(|&i| (!named(i), off(i)))
    }
}

/// What ends a route early.
#[derive(Clone, Default)]
struct Limit {
    deadline: Option<Instant>,
    remote: Option<Arc<Remote>>,
}

impl Limit {
    fn reached(&self) -> bool {
        self.deadline.is_some_and(|end| Instant::now() >= end)
            || self.remote.as_ref().is_some_and(|r| r.stopped())
    }
}

fn seconds(s: &str) -> Result<Duration, String> {
    let s: f64 = s.parse().map_err(|_| "not a number".to_string())?;
    Duration::try_from_secs_f64(s).map_err(|e| e.to_string())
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
            renegotiations: self.renegotiations,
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
            slide: !self.no_slide,
            pairs: !self.no_pairs,
            cleanup_length: !self.no_cleanup_length,
            present_factor: self.present_factor,
            present_growth: self.present_growth,
            present_max: self.present_max,
            history_factor: self.history_factor,
            only: None,
        }
    }

    /// The pads of `--net` and `--pads`; `None` if there is no selection.
    fn only(&self, board: &Board) -> Result<Option<Vec<usize>>> {
        if self.nets.is_empty() && self.pads.is_none() {
            return Ok(None);
        }
        let mut only = Vec::new();
        for name in &self.nets {
            let Some(net) = board.nets.iter().find(|n| n.name == *name) else {
                bail!("the board has no net {name}");
            };
            let of_net = |&i: &usize| board.pads[i].net == Some(net.id);
            only.extend((0..board.pads.len()).filter(of_net));
        }
        if let Some(path) = &self.pads {
            let src = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            let pads: Vec<SelectedPad> = serde_json::from_str(&src)
                .with_context(|| format!("parsing {}", path.display()))?;
            for pad in &pads {
                let Some(i) = pad.find(board) else {
                    bail!("the board has no pad {} of net {}", pad.name, pad.net);
                };
                only.push(i);
            }
        }
        only.sort_unstable();
        only.dedup();
        Ok(Some(only))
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
            if res.stopped {
                eprintln!("stopped early");
            }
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
            let is_kicad = input.extension().is_some_and(|e| e == "kicad_pcb");
            let out = output.unwrap_or_else(|| {
                if is_dsn {
                    input.with_extension("ses")
                } else if is_kicad {
                    input.with_extension("routed.kicad_pcb")
                } else {
                    input.with_extension("routed.json")
                }
            });
            let text = if out.extension().is_some_and(|e| e == "ses") {
                sigil_io::specctra::to_ses(&board)
            } else if out.extension().is_some_and(|e| e == "kicad_pcb") {
                anyhow::ensure!(is_kicad, "writing .kicad_pcb requires a .kicad_pcb input");
                let src = std::fs::read_to_string(&input)
                    .with_context(|| format!("reading {}", input.display()))?;
                sigil_io::kicad::write_pcb(&src, &board, &res.tracks, &res.vias)?
            } else {
                sigil_io::json::to_string(&board)?
            };
            std::fs::write(&out, text).with_context(|| format!("writing {}", out.display()))?;
            eprintln!("wrote {}", out.display());
            if args.remote {
                remote::print_result(&board, &res, &report);
            }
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
        Cmd::Drc {
            input,
            ses,
            limit,
            rules,
        } => {
            let mut b = load(&input)?;
            rules.apply(&mut b)?;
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
                        | IssueKind::AnnularRing
                        | IssueKind::ViaInPad => format!(
                            ", {:.4} mm < {:.4} mm",
                            to_mm(i.measured),
                            to_mm(i.required)
                        ),
                        IssueKind::PadEntry => {
                            format!(", overhangs the pad by {:.4} mm", to_mm(i.measured))
                        }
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
                stages,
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
                    // Where the route time went: see `StageTimes`.
                    "stages": stages,
                },
                "router": {
                    "nets_routed": res.routed.len(),
                    "nets_failed": res.failed.len(),
                    "grid_conflicts": res.conflicts,
                    "stopped": res.stopped,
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
            // Per kind of net, also where the router was not told.
            let roles = roles(&board, args.intent.as_deref().unwrap_or("auto"))?;
            out["roles"] = role_stats(&board, &roles);
            out["pairs"] = pair_stats(&board);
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
                    "roles": role_stats(&b, &roles),
                    "pairs": pair_stats(&b),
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
        Cmd::Intent { input } => {
            let board = load(&input)?;
            let roles = intent::guess(&board);
            let named = board.nets.iter();
            let nets: serde_json::Map<String, Value> = named
                .map(|n| (n.name.clone(), json!(roles[&n.id].name())))
                .collect();
            let out = json!({ "roles": NetRole::ALL.map(NetRole::name), "nets": nets });
            println!("{}", serde_json::to_string_pretty(&out)?);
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
    let mut board = sigil_io::load(format, &src)?;
    if matches!(format, Format::KicadPcb | Format::SpecctraDsn) {
        let pro = path.with_extension("kicad_pro");
        if pro.is_file() {
            let pro_src = std::fs::read_to_string(&pro)
                .with_context(|| format!("reading {}", pro.display()))?;
            if matches!(format, Format::KicadPcb) {
                sigil_io::kicad::apply_net_classes(&mut board, &pro_src)
                    .with_context(|| format!("parsing {}", pro.display()))?;
            }
            sigil_io::kicad::apply_kicad_pro(&mut board, &pro_src)
                .with_context(|| format!("parsing {}", pro.display()))?;
        }
    }
    Ok(board)
}

/// Roles of the nets: guessed (`auto`), and what a file as `sigil intent` prints it says instead.
fn roles(board: &Board, source: &str) -> Result<HashMap<NetId, NetRole>> {
    let mut roles = intent::guess(board);
    if source == "auto" {
        return Ok(roles);
    }
    let text = std::fs::read_to_string(source).with_context(|| format!("reading {source}"))?;
    let file: Value = serde_json::from_str(&text).with_context(|| format!("parsing {source}"))?;
    let given = file["nets"].as_object();
    let given = given.with_context(|| format!("{source}: no object \"nets\""))?;
    for (name, role) in given {
        let net = board.nets.iter().find(|n| n.name == *name);
        let net = net.with_context(|| format!("{source}: no net {name:?} on the board"))?;
        let role = role.as_str().and_then(NetRole::from_name);
        let role = role.with_context(|| {
            let known = NetRole::ALL.map(NetRole::name).join(", ");
            format!("{source}: unknown role of net {name:?}; known: {known}")
        })?;
        roles.insert(net.id, role);
    }
    Ok(roles)
}

fn pair_stats(board: &Board) -> Value {
    let s = intent::pair_stats(board);
    json!({
        "pairs": s.pairs,
        "vias": s.vias,
        "length_mm": round3(to_mm(s.length)),
        "coupled_mm": round3(to_mm(s.coupled)),
        "skew_mm": round3(to_mm(s.skew)),
    })
}

fn role_stats(board: &Board, roles: &HashMap<NetId, NetRole>) -> Value {
    let stats = intent::stats(board, roles).into_iter();
    let stats = stats.map(|(role, s)| {
        let s = json!({
            "nets": s.nets,
            "vias": s.vias,
            "length_mm": round3(to_mm(s.length)),
            "ideal_mm": round3(to_mm(s.ideal)),
            "squares": round3(s.squares),
        });
        (role.name().to_string(), s)
    });
    Value::Object(stats.collect())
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

    fn run<'a>(&self, mut tasks: Vec<Box<dyn FnOnce() + Send + 'a>>) {
        let Some(last) = tasks.pop() else {
            return;
        };
        if tasks.is_empty() {
            last();
            return;
        }
        std::thread::scope(|s| {
            for t in tasks {
                s.spawn(t);
            }
            last();
        });
    }
}

/// Where the time of one route went, measured from the progress reports (ADR-0019: the clock
/// is the front-end's). The time between two reports belongs to the stage of the later one,
/// as a report comes after the work it counts.
#[derive(Default)]
struct StageTimes {
    /// Until the first report: the grid, the nets' terminals and the first batch.
    start: f64,
    /// Seconds per stage, in the order of [`Stage`].
    stages: [f64; 4],
    /// After the last report: emitting, smoothing and spokes.
    finish: f64,
}

impl StageTimes {
    fn index(stage: Stage) -> usize {
        match stage {
            Stage::Negotiation => 0,
            Stage::Salvage => 1,
            Stage::Cleanup => 2,
            Stage::Pushing => 3,
        }
    }

    fn json(&self) -> Value {
        let mut m = serde_json::Map::new();
        m.insert("start".into(), json!(round3(self.start)));
        for stage in [
            Stage::Negotiation,
            Stage::Salvage,
            Stage::Cleanup,
            Stage::Pushing,
        ] {
            m.insert(
                stage.name().into(),
                json!(round3(self.stages[Self::index(stage)])),
            );
        }
        m.insert("finish".into(), json!(round3(self.finish)));
        Value::Object(m)
    }
}

fn route(
    board: &Board,
    backend: Backend,
    options: RouteOptions,
    threads: usize,
    limit: Limit,
) -> Result<(RouteResult, StageTimes)> {
    fn run<S: WavefrontSolver>(
        router: Router<S>,
        board: &Board,
        limit: Limit,
    ) -> Result<(RouteResult, StageTimes)> {
        let times = Rc::new(RefCell::new(StageTimes::default()));
        let begin = Instant::now();
        let last = Rc::new(Cell::new(begin));
        let first = Rc::new(Cell::new(true));
        let router = router.with_watch({
            let (times, last) = (times.clone(), last.clone());
            Box::new(move |p| {
                let now = Instant::now();
                let spent = now.duration_since(last.replace(now)).as_secs_f64();
                let mut t = times.borrow_mut();
                if first.replace(false) {
                    t.start = spent;
                } else {
                    t.stages[StageTimes::index(p.stage)] += spent;
                }
                if let Some(remote) = &limit.remote {
                    remote.progress(p);
                }
                if limit.reached() {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })
        });
        let mut router = router;
        let res = pollster::block_on(router.route(board))?;
        let mut t = times.take();
        t.finish = last.get().elapsed().as_secs_f64();
        Ok((res, t))
    }
    match backend {
        Backend::Auto | Backend::Cpu => {
            let router = Router::new(CpuSolver::default(), options)
                .with_executor(std::sync::Arc::new(Threads(threads)));
            run(router, board, limit)
        }
        Backend::Sweep => {
            let solver = SweepSolver {
                batched: true,
                ..Default::default()
            };
            run(Router::new(solver, options), board, limit)
        }
        #[cfg(feature = "gpu")]
        Backend::Gpu => {
            let gpu = pollster::block_on(sigil_gpu::GpuSolver::new())?;
            run(Router::new(gpu, options), board, limit)
        }
        #[cfg(not(feature = "gpu"))]
        Backend::Gpu => bail!("built without the `gpu` feature"),
    }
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
    /// Seconds per stage of the winning attempt.
    stages: Value,
}

/// Route `board` with `args`; with `--attempts N > 1`, N independent attempts
/// ([`optimize::variants`]) run on CPU threads (`--jobs`) and the best one by
/// [`optimize::best`] wins. GPU attempts run one after another (one device).
fn route_best(mut board: Board, args: &RouteArgs) -> Result<Routed> {
    args.rules.apply(&mut board)?;
    if let Some(source) = &args.intent {
        let roles = roles(&board, source)?;
        for net in &mut board.nets {
            net.role = roles[&net.id];
        }
    }
    let deadline = match args.time_limit {
        // An end too far away to be a point in time is none.
        Some(limit) => Instant::now().checked_add(limit),
        None => None,
    };
    let limit = Limit {
        deadline,
        remote: args.remote.then(Remote::listen),
    };
    let n = args.attempts.max(1);
    let backend = match args.backend {
        // The CPU is faster today: z80 2.2 s vs 34 s on the GPU, m68k 9.6 s vs 203 s
        // (2026-12-14). The GPU path stays for development (`-b gpu`).
        Backend::Auto => Backend::Cpu,
        b => b,
    };
    let cpu = matches!(backend, Backend::Cpu);
    let options = RouteOptions {
        only: args.only(&board)?,
        ..args.options()
    };
    let variants = optimize::variants(&options, n, cpu);
    let cores = std::thread::available_parallelism().map_or(1, |p| p.get());
    let (jobs, threads) = plan_concurrency(
        cores,
        n,
        args.jobs,
        args.threads,
        cpu || matches!(backend, Backend::Sweep),
        cpu,
    );
    let run = |i: usize| -> Result<Option<(Attempt, f64, Value)>> {
        if i > 0 && limit.reached() {
            return Ok(None);
        }
        let options = variants[i].clone();
        let t = Instant::now();
        let (res, stage_times) = route(&board, backend, options.clone(), threads, limit.clone())?;
        let route_s = t.elapsed().as_secs_f64();
        let t = Instant::now();
        let a = Attempt::new(board.clone(), options, res);
        let drc_s = t.elapsed().as_secs_f64();
        let (o, m) = (&a.options, &a.metrics);
        if n > 1 {
            eprintln!(
                "attempt {i}: seed {}, via cost {}, bend cost {}: {} vias, {:.1} mm, {} bends, {} ({route_s:.1} s)",
                o.seed,
                o.via_cost,
                o.bend_cost,
                m.vias,
                to_mm(m.length),
                m.bends,
                drc_summary(&a.report),
            );
        }
        let summary = json!({
            "seed": o.seed,
            "via_cost": o.via_cost,
            "bend_cost": o.bend_cost,
            "seconds": round3(route_s),
            "stages": stage_times.json(),
            "vias": m.vias,
            "length_mm": round3(to_mm(m.length)),
            "bends": m.bends,
            "clean": m.is_clean(),
            "stopped": a.result.stopped,
        });
        Ok(Some((a, drc_s, summary)))
    };
    let (mut done, mut drc_s, mut attempts) = (Vec::new(), Vec::new(), Vec::new());
    for r in parallel::map(&Threads(jobs), n, run) {
        if let Some((attempt, seconds, summary)) = r? {
            done.push(attempt);
            drc_s.push(seconds);
            attempts.push(summary);
        }
    }
    let best = optimize::best(&done).expect("the first attempt always runs");
    if n > 1 {
        attempts[best]["best"] = json!(true);
        eprintln!("best: attempt {best}");
    }
    let win = done.swap_remove(best);
    Ok(Routed {
        board: win.board,
        res: win.result,
        report: win.report,
        drc_s: drc_s[best],
        stages: attempts[best]["stages"].clone(),
        attempts,
    })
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

/// Choose `(jobs, threads_per_job)` for `attempts` runs on `cores` CPU cores without
/// oversubscribing when the user did not pass both flags explicitly.
fn plan_concurrency(
    cores: usize,
    attempts: usize,
    jobs: Option<usize>,
    threads: Option<usize>,
    parallel_jobs: bool,
    parallel_threads: bool,
) -> (usize, usize) {
    let cores = cores.max(1);
    let attempts = attempts.max(1);
    if !parallel_jobs {
        return (1, 1);
    }
    if !parallel_threads {
        return (jobs.unwrap_or(cores).clamp(1, attempts), 1);
    }
    match (jobs, threads) {
        (Some(j), Some(t)) => (j.clamp(1, attempts), t.max(1)),
        (Some(j), None) => {
            let j = j.clamp(1, attempts);
            (j, (cores / j).max(1))
        }
        (None, Some(t)) => {
            let t = t.max(1);
            ((cores / t).clamp(1, attempts), t)
        }
        (None, None) => {
            let j = cores.min(attempts);
            (j, (cores / j).max(1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrency_splits_cores_without_oversubscribing() {
        // Default: maximise parallel attempts first, then give each its share of cores.
        assert_eq!(plan_concurrency(10, 1, None, None, true, true), (1, 10));
        assert_eq!(plan_concurrency(10, 2, None, None, true, true), (2, 5));
        assert_eq!(plan_concurrency(10, 3, None, None, true, true), (3, 3));
        assert_eq!(plan_concurrency(10, 4, None, None, true, true), (4, 2));
        assert_eq!(plan_concurrency(10, 10, None, None, true, true), (10, 1));
        assert_eq!(plan_concurrency(10, 20, None, None, true, true), (10, 1));

        // Only --jobs: remaining cores go to threads per attempt.
        assert_eq!(plan_concurrency(10, 10, Some(2), None, true, true), (2, 5));
        assert_eq!(plan_concurrency(10, 10, Some(1), None, true, true), (1, 10));
        assert_eq!(plan_concurrency(10, 2, Some(8), None, true, true), (2, 5));

        // Only --threads: cap parallel attempts to cores / threads.
        assert_eq!(plan_concurrency(10, 10, None, Some(4), true, true), (2, 4));
        assert_eq!(
            plan_concurrency(10, 10, None, Some(10), true, true),
            (1, 10)
        );
        assert_eq!(
            plan_concurrency(10, 10, None, Some(16), true, true),
            (1, 16)
        );

        // Both explicit: respect both (clamping jobs to attempts).
        assert_eq!(
            plan_concurrency(10, 6, Some(4), Some(4), true, true),
            (4, 4)
        );
        assert_eq!(
            plan_concurrency(10, 2, Some(4), Some(4), true, true),
            (2, 4)
        );

        // Sweep (parallel jobs only) and GPU (single device).
        assert_eq!(plan_concurrency(10, 4, None, None, true, false), (4, 1));
        assert_eq!(plan_concurrency(10, 4, Some(2), None, true, false), (2, 1));
        assert_eq!(plan_concurrency(10, 4, None, None, false, false), (1, 1));
    }

    #[test]
    fn kicad_pcb_loads_and_routes_cleanly() {
        let src = r#"
(kicad_pcb (version 20240108) (generator "pcbnew")
  (layers
    (0 "F.Cu" signal)
    (1 "In1.Cu" power)
    (31 "B.Cu" signal)
    (44 "Edge.Cuts" user)
  )
  (net 0 "")
  (net 1 "SIG1")
  (net 2 "SIG2")
  (net 3 "GND")
  (gr_rect (start 0 0) (end 24 16) (layer "Edge.Cuts"))
  (footprint "R" (layer "F.Cu") (at 5 5)
    (property "Reference" "R1")
    (pad "1" smd rect (at 0 0) (size 1.0 1.0) (layers "F.Cu") (net 1 "SIG1"))
    (pad "2" smd rect (at 0 4) (size 1.0 1.0) (layers "F.Cu") (net 2 "SIG2"))
    (pad "3" smd rect (at 0 8) (size 1.0 1.0) (layers "F.Cu") (net 3 "GND"))
  )
  (footprint "R" (layer "F.Cu") (at 19 5)
    (property "Reference" "R2")
    (pad "1" smd rect (at 0 4) (size 1.0 1.0) (layers "F.Cu") (net 1 "SIG1"))
    (pad "2" smd rect (at 0 0) (size 1.0 1.0) (layers "F.Cu") (net 2 "SIG2"))
    (pad "3" thru_hole circle (at 0 8) (size 1.6 1.6) (drill 0.8) (layers "*.Cu") (net 3 "GND"))
  )
  (zone (net 3) (net_name "GND") (layer "In1.Cu")
    (polygon (pts (xy 1 1) (xy 23 1) (xy 23 15) (xy 1 15)))
  )
  (zone (net 0) (net_name "") (layer "F.Cu")
    (keepout (tracks not_allowed) (vias allowed) (copperpour allowed))
    (polygon (pts (xy 11 4) (xy 13 4) (xy 13 10) (xy 11 10)))
  )
)
"#;
        let mut board = sigil_io::load(Format::KicadPcb, src).unwrap();
        let (res, _) = route(
            &board,
            Backend::Cpu,
            RouteOptions::default(),
            2,
            Limit::default(),
        )
        .unwrap();
        assert_eq!(res.failed.len(), 0);
        res.apply(&mut board);
        let report = drc::check(&board);
        assert!(report.is_clean(), "{report:#?}");
    }
}
