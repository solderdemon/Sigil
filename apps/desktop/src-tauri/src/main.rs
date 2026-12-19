//! Sigil desktop: a thin Tauri shell. All logic lives in the `sigil-*` crates;
//! commands here only translate between JSON strings and the Rust API.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    ops::ControlFlow,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use serde::Serialize;
use sigil_router::{
    CpuSolver, Progress, RouteError, RouteOptions, Router, Watch,
    optimize::{self, Attempt},
    parallel,
};
use tauri::{State, ipc::Channel};

/// Progress is sent to the window at most this often, apart from new stages.
const UPDATE_EVERY: Duration = Duration::from_millis(100);

/// Set by [`stop_route`]. The window routes one board at a time.
#[derive(Default)]
struct Stop(Arc<AtomicBool>);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RouteResponse {
    board_json: String,
    routed: usize,
    failed: usize,
    tracks: usize,
    vias: usize,
    attempts: usize,
    backend: String,
    millis: u128,
    /// Ended early by the user.
    stopped: bool,
}

/// [`Progress`] for the window.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Update {
    attempt: usize,
    attempts: usize,
    completed: usize,
    stage: &'static str,
    pass: u32,
    done: usize,
    total: usize,
    open: usize,
    conflicts: usize,
    vias: usize,
}

impl Update {
    fn from_progress(p: &Progress, attempt: usize, attempts: usize, completed: usize) -> Self {
        Self {
            attempt,
            attempts,
            completed,
            stage: p.stage.name(),
            pass: p.pass,
            done: p.done,
            total: p.total,
            open: p.open,
            conflicts: p.conflicts,
            vias: p.vias,
        }
    }
}

/// Shared rate-limited progress reporter across one or more parallel attempts.
struct Reporter {
    stop: Arc<AtomicBool>,
    attempts: usize,
    completed: AtomicUsize,
    last: Mutex<Option<(usize, sigil_router::Stage, Instant)>>,
    send: Box<dyn Fn(Update) + Send + Sync>,
}

impl Reporter {
    fn new(
        stop: Arc<AtomicBool>,
        attempts: usize,
        send: impl Fn(Update) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            stop,
            attempts,
            completed: AtomicUsize::new(0),
            last: Mutex::new(None),
            send: Box::new(send),
        })
    }

    fn watch(self: &Arc<Self>, attempt: usize) -> Watch {
        let rep = self.clone();
        Box::new(move |p| {
            let should_send = {
                let mut last = rep.last.lock().expect("reporter mutex poisoned");
                let due = last.is_none_or(|(a, stage, t)| {
                    (a == attempt && stage != p.stage) || t.elapsed() >= UPDATE_EVERY
                });
                if due {
                    *last = Some((attempt, p.stage, Instant::now()));
                }
                due
            };
            if should_send {
                let completed = rep.completed.load(Ordering::Relaxed);
                (rep.send)(Update::from_progress(p, attempt, rep.attempts, completed));
            }
            if rep.stop.load(Ordering::Relaxed) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
    }

    fn finish_attempt(&self) {
        self.completed.fetch_add(1, Ordering::Relaxed);
    }
}

/// Route a board (Sigil JSON). `backend`: "auto" (= CPU) | "cpu" | "gpu".
#[tauri::command]
async fn route_board(
    board_json: String,
    backend: String,
    attempts: Option<usize>,
    on_progress: Channel<Update>,
    stop: State<'_, Stop>,
) -> Result<RouteResponse, String> {
    let stop = stop.0.clone();
    stop.store(false, Ordering::Relaxed);
    let attempts = attempts.unwrap_or(1).max(1);
    tauri::async_runtime::spawn_blocking(move || {
        let rep = Reporter::new(stop, attempts, move |update| {
            // Fails only when the window is gone.
            let _ = on_progress.send(update);
        });
        route_blocking(&board_json, &backend, attempts, &rep)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// End the running route; `route_board` then returns what is routed so far.
#[tauri::command]
fn stop_route(stop: State<'_, Stop>) {
    stop.0.store(true, Ordering::Relaxed);
}

fn route_blocking(
    board_json: &str,
    backend: &str,
    attempts: usize,
    rep: &Arc<Reporter>,
) -> Result<RouteResponse, String> {
    let board = sigil_io::json::from_str(board_json).map_err(|e| e.to_string())?;
    let n = attempts.max(1);
    let gpu = backend == "gpu";
    let variants = optimize::variants(&RouteOptions::default(), n, !gpu);
    let t = Instant::now();

    let (done, used): (Vec<Attempt>, &str) = if gpu {
        let mut done = Vec::with_capacity(n);
        for (i, options) in variants.into_iter().enumerate() {
            if i > 0 && rep.stop.load(Ordering::Relaxed) {
                break;
            }
            let solver =
                pollster::block_on(sigil_gpu::GpuSolver::new()).map_err(|e| e.to_string())?;
            let mut router = Router::new(solver, options.clone()).with_watch(rep.watch(i));
            let res = pollster::block_on(router.route(&board)).map_err(|e| e.to_string())?;
            done.push(Attempt::new(board.clone(), options, res));
            rep.finish_attempt();
        }
        (done, "gpu")
    } else {
        // "auto" = CPU: faster than the GPU path today (ROADMAP log, 2026-12-14).
        let cores = std::thread::available_parallelism().map_or(1, |p| p.get());
        let jobs = cores.min(n);
        let threads = (cores / jobs).max(1);
        let run = |i: usize| -> Result<Option<Attempt>, RouteError> {
            if i > 0 && rep.stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let options = variants[i].clone();
            let mut router = Router::new(CpuSolver::default(), options.clone())
                .with_executor(Arc::new(Threads(threads)))
                .with_watch(rep.watch(i));
            let res = pollster::block_on(router.route(&board))?;
            rep.finish_attempt();
            Ok(Some(Attempt::new(board.clone(), options, res)))
        };
        let mut done = Vec::with_capacity(n);
        for r in parallel::map(&Threads(jobs), n, run) {
            if let Some(a) = r.map_err(|e| e.to_string())? {
                done.push(a);
            }
        }
        (done, "cpu")
    };

    let ran = done.len();
    let best = optimize::best(&done).expect("the first attempt always runs");
    let win = done.into_iter().nth(best).expect("best index in bounds");
    Ok(RouteResponse {
        board_json: sigil_io::json::to_string(&win.board).map_err(|e| e.to_string())?,
        routed: win.result.routed.len(),
        failed: win.result.failed.len(),
        tracks: win.result.tracks.len(),
        vias: win.result.vias.len(),
        attempts: ran,
        backend: used.into(),
        millis: t.elapsed().as_millis(),
        stopped: win.result.stopped,
    })
}

/// Parse a board file's text (by extension: `dsn`, `kicad_pcb`, or `json`) into Sigil JSON.
#[tauri::command]
fn import_board(file_name: String, text: String) -> Result<String, String> {
    let lower = file_name.to_ascii_lowercase();
    let board = if lower.ends_with(".dsn") {
        sigil_io::specctra::dsn_from_str(&text)
    } else if lower.ends_with(".kicad_pcb") {
        sigil_io::kicad::from_str(&text)
    } else {
        sigil_io::json::from_str(&text)
    }
    .map_err(|e| e.to_string())?;
    sigil_io::json::to_string(&board).map_err(|e| e.to_string())
}

/// Sigil JSON → Specctra session text (for KiCad: File → Import → Specctra Session).
#[tauri::command]
fn export_ses(board_json: String) -> Result<String, String> {
    let board = sigil_io::json::from_str(&board_json).map_err(|e| e.to_string())?;
    Ok(sigil_io::specctra::to_ses(&board))
}

#[tauri::command]
async fn gpu_info() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let gpu = pollster::block_on(sigil_gpu::GpuSolver::new()).map_err(|e| e.to_string())?;
        let i = gpu.adapter_info();
        Ok(format!("{} ({:?})", i.name, i.backend))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn main() {
    tracing_subscriber::fmt().with_env_filter("info").init();
    tauri::Builder::default()
        .manage(Stop::default())
        .invoke_handler(tauri::generate_handler![
            route_board,
            stop_route,
            gpu_info,
            import_board,
            export_ses
        ])
        .run(tauri::generate_context!())
        .expect("error while running Sigil");
}

/// Scoped threads for the router's parallel PathFinder batches (ADR-0006).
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

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    const DEMO: &str = include_str!("../../../../examples/boards/demo-4layer.json");

    fn route(attempts: usize, stop: bool) -> (RouteResponse, Vec<Update>) {
        let (tx, rx) = mpsc::channel();
        let rep = Reporter::new(Arc::new(AtomicBool::new(stop)), attempts, move |u| {
            tx.send(u).unwrap();
        });
        let res = route_blocking(DEMO, "auto", attempts, &rep).unwrap();
        drop(rep);
        (res, rx.iter().collect())
    }

    #[test]
    fn a_route_reports_every_stage() {
        let (res, updates) = route(1, false);
        assert!(!res.stopped);
        assert_eq!(res.failed, 0);
        assert_eq!(res.attempts, 1);
        for stage in ["negotiation", "cleanup"] {
            assert!(updates.iter().any(|u| u.stage == stage), "{updates:?}");
        }
    }

    #[test]
    fn a_stopped_route_returns_a_board() {
        let (res, updates) = route(1, true);
        assert!(res.stopped);
        assert_eq!(res.attempts, 1);
        assert_eq!(updates.len(), 1);
        assert!(res.failed > 0);
        sigil_io::json::from_str(&res.board_json).unwrap();
    }

    #[test]
    fn multiple_attempts_return_a_clean_board() {
        let (res, updates) = route(3, false);
        assert!(!res.stopped);
        assert_eq!(res.failed, 0);
        assert_eq!(res.attempts, 3);
        assert!(updates.iter().all(|u| u.attempts == 3));
        sigil_io::json::from_str(&res.board_json).unwrap();
    }

    #[test]
    fn stopped_multi_attempt_stops_early() {
        let (res, _) = route(4, true);
        assert!(res.stopped);
        assert_eq!(res.attempts, 1);
        sigil_io::json::from_str(&res.board_json).unwrap();
    }
}
