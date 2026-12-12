# Roadmap

Living task list. Agents: tick items, add new ones, and append to the **Log** at the bottom.

## Phase 0 — Scaffold ✅

- [x] Cargo workspace, crate boundaries, toolchain pin (`rust-toolchain.toml`)
- [x] Board model in integer nm (`sigil-core`), Sigil JSON format (`sigil-io`)
- [x] Routing grid, `WavefrontSolver` trait, CPU Dijkstra reference
- [x] GPU solver: parallel Bellman-Ford in WGSL, parity test vs CPU
- [x] Simple net-by-net router (tree growth, clearance claim, tracks + vias)
- [x] CLI: `route`, `info`, `gpu-info`
- [x] WASM bindings (`routeJson`, `gpuAvailable`, `version`)
- [x] Tauri 2 desktop shell with canvas viewer
- [x] README, AGENTS.md, architecture doc, ADR-0001

## Phase 1 — A router worth benchmarking

- [ ] Benchmarks (`criterion`) + a set of reference boards of growing size
- [ ] GPU: reuse buffers across expansions (today: re-uploaded per call)
- [ ] GPU: frontier/worklist expansion instead of full-grid sweeps; adaptive batch size
- [ ] GPU: route many nets per dispatch (independent nets in disjoint regions)
- [ ] Negotiated congestion (PathFinder): history + present costs, rip-up and reroute
- [ ] 8-neighbour moves / 45° tracks, bend penalty
- [ ] Correct through-via footprint check on *all* layers during search (today only claimed after)
- [ ] Per-layer preferred direction (H/V) costs
- [ ] Design rule check (DRC) pass on the result

## Phase 2 — Real boards in, real boards out

- [ ] KiCad `.kicad_pcb` import (footprints, pads, nets, net classes, keep-outs, zones)
- [ ] KiCad export (write `segment` / `via` back)
- [ ] Specctra DSN import / SES export (interop with any EDA tool)
- [ ] Net classes: per-class width/clearance/via
- [ ] Respect pre-routed (fixed) copper, keep-out areas, board outline polygons
- [ ] Blind/buried vias, micro-vias

## Phase 3 — Quality

- [ ] Post-processing: shove/smooth, remove redundant bends, track merging
- [ ] Differential pairs, length matching
- [ ] Fan-out for BGAs
- [ ] Gridless refinement of grid routes

## Phase 4 — Products

- [ ] Desktop: proper UI framework, layer toggles, zoom/pan, progress + cancel, open/save dialogs
- [ ] Desktop: packaging/signing (macOS, Windows, Linux), `cargo tauri icon`
- [ ] WASM: publish npm package (CI), TypeScript types for the board JSON, progress callbacks
- [ ] WASM: run in a Web Worker
- [ ] CLI: KiCad plugin / batch mode
- [ ] CI: GitHub Actions (fmt, clippy, tests, wasm check, desktop build)

## Open questions

- Grid pitch vs. board size: 64M-cell cap today. Tiling / hierarchical grids?
- GPU memory budget on integrated GPUs and in browsers (WebGPU limits are lower).
- License: MIT OR Apache-2.0 assumed — confirm.

## Log

- 2026-12-12 — Phase 0 done. Demo board (4 layers, 16 nets) routes 16/16 on CPU and GPU with
  byte-identical output. GPU baseline is *slower* than CPU (≈280 ms vs ≈160 ms release, M5)
  — expected: full-grid Bellman-Ford sweeps + buffer re-upload per expansion. Phase 1 fixes that.
