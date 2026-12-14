//! `sigil-wasm` — the library a web app consumes (built with wasm-pack → npm package).
//!
//! This repo ships **no web UI**; a separate repository imports the package.
//! Keep the JS surface small, string/JSON based and stable — it is a public API.
//! Breaking changes → bump the minor version while < 1.0 and note them in CHANGELOG.
//!
//! ```js
//! import init, { version, routeJson } from "sigil-wasm";
//! await init();
//! const routed = await routeJson(boardJson, JSON.stringify({ backend: "auto" }));
//! ```

use sigil_router::{CpuSolver, RouteOptions, Router};
use wasm_bindgen::prelude::*;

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

/// Route a board given as Sigil JSON; returns the board with tracks/vias added, as JSON.
///
/// `options_json`: `{ "backend": "auto" | "cpu" | "gpu", "pitchMm"?: number, "viaCost"?: number }`
#[wasm_bindgen(js_name = routeJson)]
pub async fn route_json(board_json: &str, options_json: Option<String>) -> Result<String, JsError> {
    let mut board = sigil_io::json::from_str(board_json)?;
    let opts: serde_json::Value = match options_json {
        Some(s) => serde_json::from_str(&s)?,
        None => serde_json::Value::Null,
    };
    let backend = opts["backend"].as_str().unwrap_or("auto");
    let options = RouteOptions {
        pitch: opts["pitchMm"].as_f64().map(sigil_core::mm),
        via_cost: opts["viaCost"]
            .as_u64()
            .map(|v| v as u32)
            .unwrap_or(RouteOptions::default().via_cost),
        ..Default::default()
    };

    #[cfg(feature = "gpu")]
    if backend != "cpu" {
        match sigil_gpu::GpuSolver::new().await {
            Ok(gpu) => {
                let res = Router::new(gpu, options).route(&board).await?;
                res.apply(&mut board);
                return Ok(sigil_io::json::to_string(&board)?);
            }
            Err(e) if backend == "gpu" => return Err(JsError::new(&e.to_string())),
            Err(_) => {}
        }
    }
    #[cfg(not(feature = "gpu"))]
    if backend == "gpu" {
        return Err(JsError::new(
            "sigil-wasm was built without the `gpu` feature",
        ));
    }

    let res = Router::new(CpuSolver::default(), options)
        .route(&board)
        .await?;
    res.apply(&mut board);
    Ok(sigil_io::json::to_string(&board)?)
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
