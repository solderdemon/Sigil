//! `sigil-gpu` — wavefront expansion on the GPU via wgpu compute shaders.
//!
//! Algorithm: parallel Bellman-Ford ("pull" relaxation). Every invocation owns one cell
//! and takes `min(dist[neighbour] + step_cost)` over its 6 neighbours, then `atomicMin`s
//! its own distance. Batches of iterations are submitted at once; a `changed` flag read
//! back after each batch tells us when the field has converged.
//!
//! This is the simplest correct GPU formulation and the baseline we benchmark against.
//! Faster variants (frontier lists, delta-stepping, many nets per dispatch) are in ROADMAP.

mod solver;

pub use solver::{GpuError, GpuSolver};
