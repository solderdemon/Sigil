//! Sigil desktop: a thin Tauri shell. All logic lives in the `sigil-*` crates;
//! commands here only translate between JSON strings and the Rust API.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    ops::ControlFlow,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use serde::Serialize;
use sigil_router::{CpuSolver, Progress, RouteError, RouteOptions, RouteResult, Router, Watch};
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
    backend: String,
    millis: u128,
    /// Ended early by the user.
    stopped: bool,
}

/// [`Progress`] for the window.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Update {
    stage: &'static str,
    pass: u32,
    done: usize,
    total: usize,
    open: usize,
    conflicts: usize,
    vias: usize,
}

impl From<&Progress> for Update {
    fn from(p: &Progress) -> Self {
        Self {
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

/// Sends updates to `report` and ends the route once `stop` is set.
fn watch(stop: Arc<AtomicBool>, report: impl Fn(Update) + 'static) -> Watch {
    let mut last = None;
    Box::new(move |p| {
        if last
            .is_none_or(|(stage, t): (_, Instant)| stage != p.stage || t.elapsed() >= UPDATE_EVERY)
        {
            last = Some((p.stage, Instant::now()));
            report(p.into());
        }
        if stop.load(Ordering::Relaxed) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// Route a board (Sigil JSON). `backend`: "auto" (= CPU) | "cpu" | "gpu".
#[tauri::command]
async fn route_board(
    board_json: String,
    backend: String,
    on_progress: Channel<Update>,
    stop: State<'_, Stop>,
) -> Result<RouteResponse, String> {
    let stop = stop.0.clone();
    stop.store(false, Ordering::Relaxed);
    tauri::async_runtime::spawn_blocking(move || {
        let watch = watch(stop, move |update| {
            // Fails only when the window is gone.
            let _ = on_progress.send(update);
        });
        route_blocking(&board_json, &backend, watch)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// End the running route; `route_board` then returns what is routed so far.
#[tauri::command]
fn stop_route(stop: State<'_, Stop>) {
    stop.0.store(true, Ordering::Relaxed);
}

fn route_blocking(board_json: &str, backend: &str, watch: Watch) -> Result<RouteResponse, String> {
    let mut board = sigil_io::json::from_str(board_json).map_err(|e| e.to_string())?;
    let options = RouteOptions::default();
    let t = Instant::now();

    let routed: Result<(RouteResult, &str), RouteError> = pollster::block_on(async {
        // "auto" = CPU: faster than the GPU path today (ROADMAP log, 2026-12-14).
        if backend == "gpu" {
            let gpu = sigil_gpu::GpuSolver::new().await?;
            let mut router = Router::new(gpu, options).with_watch(watch);
            return Ok((router.route(&board).await?, "gpu"));
        }
        let cores = std::thread::available_parallelism().map_or(1, |p| p.get());
        let mut router = Router::new(CpuSolver::default(), options)
            .with_executor(Arc::new(Threads(cores)))
            .with_watch(watch);
        Ok((router.route(&board).await?, "cpu"))
    });
    let (res, used) = routed.map_err(|e| e.to_string())?;

    res.apply(&mut board);
    Ok(RouteResponse {
        board_json: sigil_io::json::to_string(&board).map_err(|e| e.to_string())?,
        routed: res.routed.len(),
        failed: res.failed.len(),
        tracks: res.tracks.len(),
        vias: res.vias.len(),
        backend: used.into(),
        millis: t.elapsed().as_millis(),
        stopped: res.stopped,
    })
}

/// Parse a board file's text (by extension: `dsn` or `json`) into Sigil JSON.
#[tauri::command]
fn import_board(file_name: String, text: String) -> Result<String, String> {
    let board = if file_name.to_ascii_lowercase().ends_with(".dsn") {
        sigil_io::specctra::dsn_from_str(&text)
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

    fn run<'a>(&self, tasks: Vec<Box<dyn FnOnce() + Send + 'a>>) {
        std::thread::scope(|s| {
            for t in tasks {
                s.spawn(t);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    const DEMO: &str = include_str!("../../../../examples/boards/demo-4layer.json");

    fn route(stop: bool) -> (RouteResponse, Vec<Update>) {
        let (tx, rx) = mpsc::channel();
        let watch = watch(Arc::new(AtomicBool::new(stop)), move |u| {
            tx.send(u).unwrap();
        });
        let res = route_blocking(DEMO, "auto", watch).unwrap();
        (res, rx.iter().collect())
    }

    #[test]
    fn a_route_reports_every_stage() {
        let (res, updates) = route(false);
        assert!(!res.stopped);
        assert_eq!(res.failed, 0);
        for stage in ["negotiation", "cleanup"] {
            assert!(updates.iter().any(|u| u.stage == stage), "{updates:?}");
        }
    }

    #[test]
    fn a_stopped_route_returns_a_board() {
        let (res, updates) = route(true);
        assert!(res.stopped);
        assert_eq!(updates.len(), 1);
        assert!(res.failed > 0);
        sigil_io::json::from_str(&res.board_json).unwrap();
    }
}
