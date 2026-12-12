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

## North star

Route [`examples/boards/solderdemon/z80.dsn`](examples/boards/solderdemon/README.md) to
0 unconnected / 0 DRC in **≤ 10 s** on an Apple M5 — Freerouting 2.4.1 needs **210 s**
(≥ 20× faster) — with vias/length within ~10% of its result. Then the 4-layer
`m68k-030-cpu.dsn`. Every Phase 1 item is judged by its effect on these numbers.

## Phase 1 — Beat Freerouting on a real board

Order matters: each step unblocks the next.

1. **Specctra DSN in / SES out** (`sigil-io::specctra`)
   - [x] S-expression lexer/parser (generic, reused later for `.kicad_pcb`)
   - [x] DSN → Board: boundary polygon, layers, padstacks (rect/circle/polygon/path, per layer),
         components with placement + rotation + side, nets, net classes, rules, pre-routed wiring
   - [ ] DSN keep-outs (`keepout`, `via_keepout`, `wire_keepout`), typed clearances (`smd_smd`)
   - [ ] Pads on the back side: implemented (mirror + layer flip) but no test board has any
   - [x] Board → SES (`wires` + `vias` in the session format KiCad imports)
   - [ ] Verify the SES imports cleanly in KiCad 10 (manual check)
   - [x] Tests: z80 + m68k load; Freerouting's z80 SES lands on our pads (>97%); SES round-trip
   - Payoff: Sigil becomes a drop-in replacement for the Freerouting jar in the existing
     SolderDemon `route_card.py` / routing-swarm flow — KiCad imports the SES as-is.
2. **Measurement**
   - [ ] `sigil bench <dsn>`: wall time per stage, unconnected, vias, length, DRC count; JSON output
   - [ ] Built-in DRC (clearance track/pad/via, per-rule) so we count violations ourselves
   - [ ] Compare against `z80.freerouting-swarm.json`; criterion micro-benches for the solver
3. **Model correctness for real boards** (z80 must be *routable*, not just parseable)
   - [x] Polygon outline rasterisation (edge margin is approximate); pads with rotation; THT pads on all layers
   - [x] Net-class track width/clearance in claim + emitted geometry
   - [ ] Wide (power) tracks: search ignores our own width vs. other nets' keep-outs
   - [ ] Count unrouted *connections*, not nets; keep partially routed nets
   - [ ] Through-via footprint checked on *all* layers during search, not only after
   - [ ] SMD-SMD clearance
   - [ ] 8-neighbour moves (45°) + bend penalty; per-layer preferred direction (H on F.Cu, V on B.Cu)
4. **Negotiated congestion (PathFinder)** — the algorithm that gets dense boards to 0 unrouted
   - [ ] Present-sharing + history costs, iterate until no overused cells
   - [ ] Rip-up & reroute only the nets touching congestion
   - [ ] Every iteration reroutes many nets → this is where the GPU pays off
5. **GPU fast path** (`sigil-gpu`)
   - [ ] Persistent device buffers; upload only changed cost/owner ranges
   - [ ] Per-connection bounding-box windows (expand a sub-grid, not the whole board)
   - [ ] Goal-directed expansion (A* potential) + early exit when targets settle
   - [ ] Frontier/worklist or delta-stepping instead of full-grid Bellman-Ford sweeps
   - [ ] **Batch many connections per dispatch** (disjoint windows → one dispatch): the main multiplier
   - [ ] CPU fallback stays multi-threaded (rayon over independent windows) for no-GPU machines
6. **Usable from day one**
   - [ ] Desktop: open `.dsn`, live progress per PathFinder iteration, cancel, layer toggles, zoom/pan, save `.ses`
   - [x] CLI: `sigil route board.dsn -o board.ses`
   - [ ] Desktop: open `.dsn` ✅ and save `.ses` ✅ — progress/cancel/layers still to do
   - [ ] Hook into the SolderDemon `route_card.py` / swarm flow in place of the Freerouting jar

## Phase 2 — Native KiCad

- [ ] `.kicad_pcb` import (reuse the S-expr parser): footprints, pads, zones, keep-outs, net classes
- [ ] Write routed `segment` / `via` back into `.kicad_pcb` (no DSN/SES round-trip needed)
- [ ] Respect pre-routed (locked) copper; incremental routing of selected nets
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
- DSN-first vs KiCad-first: DSN first (smaller format, drop-in for Freerouting); KiCad native in Phase 2.

## Log

- 2026-12-12 — Phase 0 done. Demo board (4 layers, 16 nets) routes 16/16 on CPU and GPU with
  byte-identical output. GPU baseline is *slower* than CPU (≈280 ms vs ≈160 ms release, M5)
  — expected: full-grid Bellman-Ford sweeps + buffer re-upload per expansion. Phase 1 fixes that.
- 2026-12-12 — Added SolderDemon reference boards (z80 2-layer, m68k-030-cpu 4-layer) and
  the Freerouting baseline (z80: 210.8 s, 0 unconnected, 194 vias). Phase 1 rewritten around it.
- 2026-12-12 — Specctra DSN/SES done. First real runs (greedy, no rip-up), Apple M5, release:
  z80: 68/95 nets, 157 vias, 5 033 mm — CPU 2.4 s, GPU 8.4 s. m68k-030-cpu (4 layers):
  124/139 nets, 698 vias — CPU 42 s. Failures are mostly big late nets (/GND, /+5V, buses)
  → PathFinder is the next real lever; GPU is still slower than CPU (full-grid sweeps).
