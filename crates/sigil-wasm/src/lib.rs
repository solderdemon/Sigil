//! `sigil-wasm` — the library a web app consumes (built with wasm-pack → npm package).
//!
//! This repo ships **no web UI**; a separate repository imports the package.
//! Keep the JS surface small, string/JSON based and stable — it is a public API.
//! Breaking changes → bump the minor version while < 1.0 and note them in CHANGELOG.
//!
//! ```js
//! import init, { version, routeJson } from "sigil-wasm";
//! await init();
//! const routed = await routeJson(boardJson, JSON.stringify({ attempts: 4 }), (progress) => {
//!   postMessage(JSON.parse(progress));
//!   return !stopRequested; // `false` ends the route with what is there
//! });
//! ```

use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
};

use serde::Deserialize;
use sigil_core::Board;
use sigil_router::{
    CpuSolver, Progress, RouteOptions, RouteResult, Router, WavefrontSolver,
    optimize::{self, Attempt},
};
use wasm_bindgen::prelude::*;

/// Shapes of the JSON strings, for TypeScript users.
#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = include_str!("types.d.ts");

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
}

/// Crate version, for compatibility checks on the JS side.
#[wasm_bindgen]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Is WebGPU usable in this browser (and compiled in)?
#[wasm_bindgen(js_name = gpuAvailable)]
pub async fn gpu_available() -> bool {
    #[cfg(feature = "gpu")]
    {
        sigil_gpu::GpuSolver::new().await.is_ok()
    }
    #[cfg(not(feature = "gpu"))]
    {
        false
    }
}

/// Options of [`route_json`], all optional. Unknown ones are ignored.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Options {
    backend: Option<String>,
    pitch_mm: Option<f64>,
    via_cost: Option<u32>,
    push_passes: Option<u32>,
    seed: Option<u64>,
    attempts: Option<usize>,
    time_limit_ms: Option<f64>,
}

impl Options {
    fn parse(json: Option<&str>) -> Result<Self, serde_json::Error> {
        // `null` = no options.
        let options: Option<Self> = json.map_or(Ok(None), serde_json::from_str)?;
        Ok(options.unwrap_or_default())
    }

    fn route_options(&self) -> RouteOptions {
        let default = RouteOptions::default();
        RouteOptions {
            pitch: self.pitch_mm.map(sigil_core::mm),
            via_cost: self.via_cost.unwrap_or(default.via_cost),
            push_passes: self.push_passes.unwrap_or(default.push_passes),
            seed: self.seed.unwrap_or(default.seed),
            ..default
        }
    }
}

fn progress_json(p: &Progress, attempt: usize, attempts: usize) -> String {
    serde_json::json!({
        "attempt": attempt,
        "attempts": attempts,
        "stage": p.stage.name(),
        "pass": p.pass,
        "done": p.done,
        "total": p.total,
        "open": p.open,
        "conflicts": p.conflicts,
        "vias": p.vias,
    })
    .to_string()
}

/// What ends a route early: the caller's callback or the time limit.
struct Stop {
    on_progress: Option<js_sys::Function>,
    /// In ms since the epoch.
    deadline: Option<f64>,
    stopped: Cell<bool>,
    /// What the callback threw.
    error: RefCell<Option<JsValue>>,
}

impl Stop {
    fn ask(&self, p: &Progress, attempt: usize, attempts: usize) -> ControlFlow<()> {
        let mut stop = self.deadline.is_some_and(|end| js_sys::Date::now() >= end);
        if let Some(f) = &self.on_progress {
            match f.call1(&JsValue::NULL, &progress_json(p, attempt, attempts).into()) {
                // Only `false`: a callback without a return value goes on.
                Ok(v) => stop |= v == JsValue::FALSE,
                Err(e) => {
                    *self.error.borrow_mut() = Some(e);
                    stop = true;
                }
            }
        }
        if stop {
            self.stopped.set(true);
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

async fn run<S: WavefrontSolver>(
    router: Router<S>,
    board: &Board,
    stop: &Rc<Stop>,
    (attempt, attempts): (usize, usize),
) -> Result<RouteResult, JsError> {
    let stop = stop.clone();
    let mut router = router.with_watch(Box::new(move |p| stop.ask(p, attempt, attempts)));
    Ok(router.route(board).await?)
}

/// Route a board given as Sigil JSON; returns the board with tracks/vias added, as JSON.
///
/// `options_json`: see `RouteOptions` in the TypeScript types. `"auto"` (the default backend)
/// is the fastest one: the CPU today, as in the CLI and the desktop app. `"gpu"` fails if
/// WebGPU is not usable.
///
/// `on_progress` is called often with a `RouteProgress` as JSON. When it returns `false`, the
/// route ends early with what is there by then: without faults, but maybe incomplete.
#[wasm_bindgen(js_name = routeJson)]
pub async fn route_json(
    board_json: &str,
    options_json: Option<String>,
    on_progress: Option<js_sys::Function>,
) -> Result<String, JsValue> {
    let opts = Options::parse(options_json.as_deref()).map_err(JsError::from)?;
    let stop = Rc::new(Stop {
        on_progress,
        deadline: opts.time_limit_ms.map(|ms| js_sys::Date::now() + ms),
        stopped: Cell::new(false),
        error: RefCell::new(None),
    });
    let routed = route_best(board_json, &opts, &stop).await;
    match stop.error.take() {
        Some(thrown) => Err(thrown),
        None => Ok(routed?),
    }
}

/// All attempts, one after another, and the best of them.
async fn route_best(board_json: &str, opts: &Options, stop: &Rc<Stop>) -> Result<String, JsError> {
    let board = sigil_io::json::from_str(board_json)?;
    let gpu = match opts.backend.as_deref() {
        None | Some("auto" | "cpu") => false,
        Some("gpu") => true,
        Some(other) => return Err(JsError::new(&format!("unknown backend {other:?}"))),
    };
    let n = opts.attempts.unwrap_or(1).max(1);
    let mut done: Vec<Attempt> = Vec::new();
    for (i, options) in optimize::variants(&opts.route_options(), n, !gpu)
        .into_iter()
        .enumerate()
    {
        let result = if gpu {
            route_on_gpu(options.clone(), &board, stop, (i, n)).await?
        } else {
            let router = Router::new(CpuSolver::default(), options.clone());
            run(router, &board, stop, (i, n)).await?
        };
        done.push(Attempt::new(board.clone(), options, result));
        // Only the best is kept: boards can be big.
        let best = optimize::best(&done).unwrap_or(0);
        done.swap(0, best);
        done.truncate(1);
        if stop.stopped.get() {
            break;
        }
    }
    Ok(sigil_io::json::to_string(&done.remove(0).board)?)
}

#[cfg(feature = "gpu")]
async fn route_on_gpu(
    options: RouteOptions,
    board: &Board,
    stop: &Rc<Stop>,
    attempt: (usize, usize),
) -> Result<RouteResult, JsError> {
    let gpu = sigil_gpu::GpuSolver::new().await?;
    run(Router::new(gpu, options), board, stop, attempt).await
}

#[cfg(not(feature = "gpu"))]
async fn route_on_gpu(
    _: RouteOptions,
    _: &Board,
    _: &Rc<Stop>,
    _: (usize, usize),
) -> Result<RouteResult, JsError> {
    Err(JsError::new(
        "sigil-wasm was built without the `gpu` feature",
    ))
}

/// Specctra DSN text (as exported by KiCad for Freerouting) → Sigil board JSON.
#[wasm_bindgen(js_name = dsnToJson)]
pub fn dsn_to_json(dsn: &str) -> Result<String, JsError> {
    let board = sigil_io::specctra::dsn_from_str(dsn)?;
    Ok(sigil_io::json::to_string(&board)?)
}

/// Sigil board JSON → Specctra session (`.ses`) text with its tracks and vias.
#[wasm_bindgen(js_name = boardToSes)]
pub fn board_to_ses(board_json: &str) -> Result<String, JsError> {
    let board = sigil_io::json::from_str(board_json)?;
    Ok(sigil_io::specctra::to_ses(&board))
}

/// Design-rule check of a board (Sigil JSON) on the real copper shapes, as JSON:
/// `{ "violations": [{ "kinds": ["track", "pad"], "layer": 0, "nets": [1, null],
///   "at": { "x", "y" }, "gap": nm, "required": nm }], "unconnected": n,
///   "incomplete_nets": [netId] }`. Lengths in nm; `gap <= 0` is a short.
#[wasm_bindgen(js_name = drcJson)]
pub fn drc_json(board_json: &str) -> Result<String, JsError> {
    let board = sigil_io::json::from_str(board_json)?;
    Ok(serde_json::to_string(&sigil_core::drc::check(&board))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_read_from_json() {
        let default = RouteOptions::default();
        for nothing in [None, Some("null"), Some("{}"), Some(r#"{"unknown": 1}"#)] {
            let o = Options::parse(nothing).unwrap().route_options();
            assert_eq!((o.via_cost, o.seed), (default.via_cost, 0));
        }
        let o = Options::parse(Some(
            r#"{"pitchMm": 0.1, "viaCost": 60, "pushPasses": 4, "seed": 7, "attempts": 3}"#,
        ))
        .unwrap();
        assert_eq!(o.attempts, Some(3));
        let o = o.route_options();
        assert_eq!(o.pitch, Some(sigil_core::mm(0.1)));
        assert_eq!((o.via_cost, o.push_passes, o.seed), (60, 4, 7));
        assert!(Options::parse(Some(r#"{"viaCost": "a lot"}"#)).is_err());
    }
}
