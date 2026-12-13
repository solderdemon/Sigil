//! `sigil-gpu` — wavefront expansion on the GPU via wgpu compute shaders.
//!
//! Algorithm: parallel Bellman-Ford ("pull" relaxation). Every invocation owns one cell
//! and takes `min(dist[neighbour] + step_cost)` over its 6 neighbours, then `atomicMin`s
//! its own distance. Batches of iterations are submitted at once; a `changed` flag read
//! back after each batch tells us when the field has converged.
//!
//! This is the simplest correct GPU formulation and the baseline we benchmark against.
//!
//! The router's batched path (ADR-0002) uses [`sweep`] instead: directional sweeps over
//! many search windows per dispatch (`WavefrontSolver::solve_batch`).

mod solver;
pub mod sweep;

pub use solver::{GpuError, GpuSolver};
pub use sweep::BatchStats;
