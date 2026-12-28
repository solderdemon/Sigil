//! `sigil-router` — the routing engine.
//!
//! Pipeline: [`Board`](sigil_core::Board) → [`RoutingGrid`] (rasterised obstacles, per-cell
//! cost and owner) → repeated wavefront expansions by a [`WavefrontSolver`] → backtrace →
//! tracks + vias.
//!
//! The solver is the hot loop and the only thing that differs between CPU and GPU:
//! [`CpuSolver`] here is the *reference* implementation; `sigil-gpu` provides the wgpu one.
//! Every solver must produce the same distance field as [`CpuSolver`] (tests enforce it).
//!
//! The solver API is `async` because on wasm32/WebGPU we cannot block on GPU readback.
//! Native callers just use `pollster::block_on`.

mod align;
pub mod cpu;
pub mod engine;
pub mod error;
pub mod grid;
pub mod optimize;
pub mod pairs;
pub mod parallel;
pub mod progress;
pub mod slide;
pub mod smooth;
pub mod solver;
pub mod spokes;
pub mod sweep;
pub mod vias;
mod view;
pub mod widen;
pub mod window;

pub use cpu::CpuSolver;
pub use engine::{RouteOptions, RouteResult, Router, Selected};
pub use error::RouteError;
pub use grid::{CellIdx, RoutingGrid};
pub use progress::{Progress, Stage, Watch};
pub use solver::{
    CellDelta, DistanceField, GridPath, GridProblem, INF, WaveRequest, WavefrontSolver,
    next_grid_epoch,
};
pub use sweep::{SweepSolver, SweepStats};
pub use window::{WindowBound, WindowProblem};
