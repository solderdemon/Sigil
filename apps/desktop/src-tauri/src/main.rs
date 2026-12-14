//! Sigil desktop: a thin Tauri shell. All logic lives in the `sigil-*` crates;
//! commands here only translate between JSON strings and the Rust API.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::Serialize;
use sigil_router::{CpuSolver, RouteOptions, RouteResult, Router};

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
}

/// Route a board (Sigil JSON). `backend`: "auto" (= CPU) | "cpu" | "gpu".
#[tauri::command]
async fn route_board(board_json: String, backend: String) -> Result<RouteResponse, String> {
    tauri::async_runtime::spawn_blocking(move || route_blocking(&board_json, &backend))
        .await
        .map_err(|e| e.to_string())?
}

fn route_blocking(board_json: &str, backend: &str) -> Result<RouteResponse, String> {
    let mut board = sigil_io::json::from_str(board_json).map_err(|e| e.to_string())?;
    let options = RouteOptions::default();
    let t = std::time::Instant::now();

    let (res, used): (RouteResult, &str) = pollster::block_on(async {
        // "auto" = CPU: faster than the GPU path today (ROADMAP log, 2026-12-14).
        if backend == "gpu" {
            match sigil_gpu::GpuSolver::new().await {
                Ok(gpu) => {
                    return Router::new(gpu, options.clone())
                        .route(&board)
                        .await
                        .map(|r| (r, "gpu"));
                }
                Err(e) if backend == "gpu" => return Err(e.into()),
                Err(e) => tracing::warn!("GPU unavailable ({e}), using CPU"),
            }
        }
        let cores = std::thread::available_parallelism().map_or(1, |p| p.get());
        Router::new(CpuSolver::default(), options)
            .with_executor(std::sync::Arc::new(Threads(cores)))
            .route(&board)
            .await
            .map(|r| (r, "cpu"))
    })
    .map_err(|e| e.to_string())?;

    res.apply(&mut board);
    Ok(RouteResponse {
        board_json: sigil_io::json::to_string(&board).map_err(|e| e.to_string())?,
        routed: res.routed.len(),
        failed: res.failed.len(),
        tracks: res.tracks.len(),
        vias: res.vias.len(),
        backend: used.into(),
        millis: t.elapsed().as_millis(),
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
        .invoke_handler(tauri::generate_handler![
            route_board,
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
