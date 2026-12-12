# ADR-0001: Rust + wgpu + Tauri + wasm-bindgen

Date: 2026-12-12 · Status: accepted

## Context
We need one routing engine usable from a script/CLI, a desktop app and the web, with the
hot loop on the GPU on every platform (macOS/Metal, Windows/DX12/Vulkan, Linux/Vulkan,
browser/WebGPU).

## Decision
- **Rust** workspace, engine split into small crates (`core`, `io`, `router`, `gpu`).
- **wgpu** + **WGSL** compute shaders: one shader source runs on Metal, Vulkan, DX12 and
  WebGPU. Rejected: CUDA (NVIDIA-only, no web), OpenCL (no web, fading on macOS),
  rust-gpu (less mature, harder to debug than WGSL).
- **Tauri 2** for desktop: Rust backend calls the engine directly; small binaries.
- **wasm-bindgen / wasm-pack** for the web library, published as an npm package and consumed
  by a separate web repository.
- **Integer nanometres** for all lengths (like KiCad) — exact geometry, no float drift.
- CPU Dijkstra is kept forever as the reference; GPU must match it exactly.

## Consequences
- Solver API must be async (WebGPU cannot block).
- Engine crates must avoid `std::fs`, threads and `Instant` to stay wasm-compatible.
