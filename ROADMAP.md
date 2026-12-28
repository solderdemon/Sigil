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

## Finish line of version 0.1 (agreed with the owner on 2026-12-24)

0.1 is done when Sigil beats Freerouting **2.6.0** on boards that are not ours, over several seeds
(`scripts/compare_freerouting.py`; KiCad judges where there is a `.kicad_pcb`, `scripts/kicad_check.py`):

- **Quality:** more boards completely connected, and no more faults.
- **Vias and length:** on boards that both complete, the median is no worse.
- **Speed:** the median time is lower.

It does not take a win on every board; the losses are published with the rest.

- [x] Features are frozen until then: pairs, roles, language models, GPU and integrations stay as they are
- [x] Exam against 2.6.0: eight boards fixed beforehand, KiCad as the judge
- [x] Fix what the exam shows as lost, judged on holdout, **in at most two rounds** (one was used); what is left then is a known limit
- [ ] Not done, known limit. Speed: with 8 threads 28 % of the clean-up is waiting for the slowest move of a group
- [x] Exam again, table of results in the README
- [x] Commit, tag and publish 0.1: binaries from `.github/workflows/release.yml`

Measured: quality is met on 15 of 16 boards (11 complete against 1), speed is met (median 50 s against 120 s). **Vias and length cannot be judged**:
no board was completed by both. Several seeds were run on Corne and Ferris only, not in the exam.

## Phase 1 — Beat Freerouting on a real board

Order matters: each step unblocks the next.

1. **Specctra DSN in / SES out** (`sigil-io::specctra`)
   - [x] S-expression lexer/parser (generic, reused later for `.kicad_pcb`)
   - [x] DSN → Board: boundary polygon, layers, padstacks (rect/circle/polygon/path, per layer),
         components with placement + rotation + side, nets, net classes, rules, pre-routed wiring
   - [x] DSN keep-outs (`keepout`, `via_keepout`, `wire_keepout`; [ADR-0008](docs/adr/0008-keepouts-and-existing-copper.md))
   - [x] Copper planes (`plane`, [ADR-0010](docs/adr/0010-copper-planes.md)): real fill in the
         DRC, pads connected to planes on `power` layers. `smd_smd` is pad-to-pad, i.e.
         placement: nothing to do for routing
   - [x] Planes: convergence on dense PGA boards. Conflicts are solved by negotiating again (ADR-0012, update);
         m68k-030-cpu with GND / +5V planes: 8 seeds in KiCad, 0 open, 0 errors (see the log of 2026-12-19)
   - [x] Full zones on inner layers marked `signal` are used as planes
         ([ADR-0017](docs/adr/0017-full-zones-on-signal-layers.md))
   - [x] Pours on *outer* layers as connections: tried, no gain, dropped
         ([ADR-0017](docs/adr/0017-full-zones-on-signal-layers.md))
   - [x] EasyEDA files (`(PCB`, lengths in 10 mil although they say mil)
   - [x] EasyEDA: sessions in its own unit, 10 mil, and with its names of vias (`Board::easyeda`)
   - [x] Clean-up that goes on without a gain: on to the last round (ADR-0013, update)
   - [x] EasyEDA: check a session with an import there (EasyEDA Pro, rosco_m68k: imported without an error, the routing
         appeared; EasyEDA's own DRC not looked at)
   - [x] Issue289 FHT-8086 (EasyEDA, 6 layers): 57 of 637 connections stay open (were 71–77). Accepted as
         a limit: lack of room, not of ways out (ADR-0018). At y = 88 mm 89 nets must cross a line with room
         for 102 tracks on six layers, Sigil gets ~80 through (11 are second crossings of one net). Freerouting
         2.4.1 had 273 open. Possible general gain, not board-specific: fewer second crossings of one net
   - [x] Vias keep off the holes of through-hole pads of their own net (KiCad `hole_to_hole`):
         no drills in the DSN, so the hole is taken to be as big as the pad allows
   - [x] Pad shapes: ovals and rounded rectangles recognised (`PadShape::RoundRect`), others
         stay bounding boxes — needed for a DRC that agrees with KiCad
   - [x] Pads that are off-centre, turned by odd angles or irregular keep their outline (`PadShape::Polygon`,
         [ADR-0020](docs/adr/0020-exact-pad-outlines.md)); `custom` and `trapezoid` pads of `.kicad_pcb` are still their plain `size`
   - [x] Pads on the back side: where KiCad has them, for flipped parts at six angles
         (`scripts/gen_back_side_test.py`)
   - [x] Board → SES (`wires` + `vias` in the session format KiCad imports)
   - [x] The SES imports into KiCad 10 (z80, m68k; KiCad's DRC: see the log, 2026-12-15)
   - [x] Tests: z80 + m68k load; Freerouting's z80 SES lands on our pads (>97%); SES round-trip
   - Payoff: Sigil becomes a drop-in replacement for the Freerouting jar in the existing
     SolderDemon `route_card.py` / routing-swarm flow — KiCad imports the SES as-is.
2. **Measurement**
   - [x] `sigil bench <dsn> [--reference <ses>]`: JSON with load/route/drc seconds, router
         stats, unconnected, vias, length, DRC by kind — for Sigil and the reference SES
   - [x] **Built-in geometric DRC** (`sigil_core::drc`, `sigil drc`, WASM `drcJson`):
         track/via/pad clearance on real shapes + connectivity (unconnected *connections*).
         Validated: Freerouting's z80 SES → 0 violations, 0 unconnected (as in KiCad)
   - [x] DRC manufacturability ([ADR-0007](docs/adr/0007-manufacturability-checks.md)):
         board-edge clearance, via hole-to-hole and annular ring, dangling tracks, weak
         connections (errors); acute angles, useless vias (warnings). Router keeps them
   - [x] KiCad as the judge: `scripts/kicad_check.py` (DSN export → route → SES import → KiCad DRC)
   - [x] DRC: acute angles at T-junctions in the middle of a track (ADR-0007, update)
   - [x] DRC: typed (`smd_smd`) clearances: left out on purpose, they are pad-to-pad (placement); see ADR-0007, update
   - [x] DRC + router: pad-hole spacing with the pad drills of `.kicad_pcb` (a DSN has none); ADR-0007, update
   - [ ] Pad drills: slot shapes (now: a circle of the larger side); offsets are done (ADR-0020)
   - [x] Router: fewer `PadEntry` warnings (z80 32 → 0, m68k 73 → 5): unfix bends inside pads in `smooth`,
         guard pad entries on shortcuts/chamfers, slide oblique rim bends, and merge collinear segments inside pads
   - [x] DFM: via in pad (`ViaInPad`) and off-centre / corner track entry into pads (`PadEntry`) as
         DRC warnings (ADR-0007, update); teardrops cannot be exported in SES and wait for native `.kicad_pcb`
   - [x] Per-stage timings of a route: `sigil bench` → `seconds.stages` (start, negotiation, salvage, cleanup, pushing, finish);
         taken from the progress reports, so the router has no clock. Grid build is inside `start`, emit inside `finish`
   - [x] Criterion micro-benches for the CPU solver (`cargo bench -p sigil-router`): full field, A*, windowed, with and without
         a bend cost, on a synthetic grid
3. **Model correctness for real boards** (z80 must be *routable*, not just parseable)
   - [x] Polygon outline rasterisation (edge margin is approximate); pads with rotation; THT pads on all layers
   - [x] Net-class track width/clearance in claim + emitted geometry
   - [x] Fine-pitch pads between grid lines: exact escapes ([ADR-0009](docs/adr/0009-fine-pitch-escapes.md))
   - [x] Neck-down to the default width in escapes (ADR-0012)
   - [x] Neck-down below the default width: opt-in, `--neck-width-mm` (ADR-0014)
   - [x] Take the minimum track width from the board's own rules (`sigil_io::kicad::apply_kicad_pro` reads
         `min_track_width`, `min_copper_edge_clearance`, `min_hole_clearance`, `min_via_annular_width` from
         companion `.kicad_pro` into `DesignRules`; used as default escape `neck_width`)
   - [x] The larger clearance of two nets counts, bans per rule class
         ([ADR-0011](docs/adr/0011-clearance-between-net-classes.md))
   - [x] Boards that do not converge: bounded `present`, single connections given up instead of
         nets ([ADR-0012](docs/adr/0012-incomplete-routings.md))
   - [x] Salvage that may also move neighbours ([ADR-0013](docs/adr/0013-pushing-nets-aside.md))
   - [x] Time on boards with big nets ([ADR-0015](docs/adr/0015-continued-searches.md))
   - [ ] Time on boards that do not converge (Issue103, seed 0: 435 s for 1 open connection; it was ~100 s
         for 17–30 open before renegotiation, 427e95b). Five ideas tried without success, see the logs of
         2026-12-16 and 2026-12-21; what is left is the inner loop of the A* (~60 ns per heap pop), a solver
         that does not mind big searches (GPU), or a time budget for renegotiation and pushing
   - [x] Pads that need more than a straight escape and a jog
         ([ADR-0014](docs/adr/0014-ways-out-around-corners.md))
   - [x] Narrow gaps between pins that no grid line ran through
         ([ADR-0018](docs/adr/0018-where-the-grid-starts.md))
   - [ ] Conflicts that stay on dense boards (RoyalBlue54L 10)
   - [x] Thermal spokes: counted as KiCad does, missing ones added after routing
         ([ADR-0016](docs/adr/0016-thermal-spokes.md))
   - [x] Islands closed by foreign tracks: stitched to another layer with a via (ADR-0016)
   - [x] Starved pads that are joined on another layer only (ADR-0016)
   - [x] Too many vias on solderdemon_6502-handheld: 153 and 149 with the defaults (seeds 0 and 1),
         Freerouting 156 (ADR-0013, ADR-0016)
   - [ ] Time of one attempt: z80 18 s, above the target of 10 s; the clean-up takes most of it
   - [ ] Starved thermals that are left (KiCad errors; z80 0–2, Freerouting's z80 0; z80-lite 5–6): KiCad
         counts one spoke fewer than we do
   - [x] Via size per net class (`use_via`,
         [ADR-0011](docs/adr/0011-clearance-between-net-classes.md))
   - [x] `sigil drc` options for plane clearance and thermal gap (`RuleArgs`: `--plane-layer`,
         `--plane-clearance-mm`, `--thermal-gap-mm`, `--edge-clearance-mm`)
   - [x] Cut-outs inside the board: KiCad writes them as `(keepout "" (polygon signal …))` in the
         structure; copper keeps the edge clearance from them (`Keepout::cutout`)
   - [x] Several board outlines in one DSN (panels, Issue034): all `(boundary …)` polygons loaded into
         `Board::boundary` + `Board::extra_boundaries` (DRC, planes, grid, align, desktop viewer)
   - [x] Pads on or over the board edge (Issue110): reached at the inner part of their copper
   - [x] Copper-to-edge: `--edge-clearance-mm` (the DSN has no rule). Default stays 0.3 mm;
         KiCad's 0.5 mm as the default would leave 3 more nets open on the dev boards
   - [x] Wide (power) tracks: pad keep-outs per net width (hard), wide-vs-wide footprints
   - [x] Vias keep `clearance + via radius` from other nets' pads (hard, all layers)
   - [x] Net-less pads get a clearance ring; pad rings use the exact pad shape and a
         segment-safe distance (`RoutingGrid::track_keepout`)
   - [x] Track–track footprints are tested on cell centres only (≤ ~16 µm short possible): exact now,
         also for grid steps that cut past an off-grid escape (`geometry::edge_cells`)
   - [x] Keep partially routed nets (ADR-0012)
   - [x] Through-via footprint checked on *all* layers during search (`vfp`, `via_bans`, `via_penalty` span `0..nl`)
   - [x] SMD-SMD clearance (intentionally left out as pad-to-pad placement; ADR-0007, update)
   - [x] Per-layer preferred direction (H on even layers, V on odd): grid `dir_extra`,
         `RouteOptions::wrong_way_cost` — in the shared cost model (CPU + WGSL)
   - [x] Overlapping pad clearance rings of different nets are blocked (z80 U8, 0.22 mm gaps)
   - [x] 8-neighbour moves (45°), opt-in `--diagonal` ([ADR-0003](docs/adr/0003-45-degree-steps.md)):
         DRC-clean by construction (no corner cutting, widened footprints), CPU only
   - [x] Bend cost, opt-in `--bend-cost` ([ADR-0004](docs/adr/0004-bend-cost.md)):
         A* on (cell, direction) states, CPU only. Bends −30…−50 %, vias noisy, ~2× time
   - [x] 45° copper by default through a geometric post-pass (`sigil_router::smooth`,
         [ADR-0005](docs/adr/0005-octilinear-post-pass.md)): chamfers, staircases → diagonals;
         45° steps in the search stay opt-in
   - [ ] Bend cost in the sweep/GPU solvers (direction states in `WindowProblem` + WGSL)
   - [x] 45° steps on the GPU (`wavefront.wgsl`; two diagonal scan passes `relax_diag1`/`relax_diag2` in `sweep.wgsl`,
         still 8 storage buffers; parity-tested cell-for-cell against CPU on Apple Silicon Metal)
4. **Negotiated congestion (PathFinder)** — the algorithm that gets dense boards to 0 unrouted
   - [x] Present-sharing + history costs, iterate until no conflicts (track + via footprints)
   - [x] Rip-up & reroute only the nets in conflict (both sides blamed)
   - [x] Exact centre-distance clearance on the grid (square/area tests made z80 infeasible)
   - [x] Via clean-up passes after convergence (reroute each net with expensive vias against
         fixed copper, keep if conflict-free with fewer vias) + retuned defaults
   - [x] Quality: bend cost (opt-in, ADR-0004)
   - [x] Clean-up also takes shorter paths with as many vias, on every net (default;
         `--no-cleanup-length`)
   - [x] Quality: clean-up that may also move neighbours (ADR-0013)
   - [x] Via counts swing ±15 % with any change of tie-breaking: restarts with seeded net
         orders (`--seed`, `--attempts N`, `sigil_router::optimize`), best by
         `quality::best`, attempts in parallel threads in the CLI
   - [x] Restarts in the WASM API (sequential) and the desktop app
   - [x] Post-pass: merge collinear segments, remove staircases (ADR-0005)
   - [x] Post-pass: move vias and T-junctions (`sigil_router::slide`, ADR-0005, update; `--no-slide`)
   - [ ] Post-pass: shove neighbours
   - [x] Quality metrics + gate: `sigil_core::quality`, `sigil bench --reference … --strict`
         (bends, splits, diagonal length, ratios and a score against Freerouting)
   - [ ] Every iteration reroutes many nets → this is where the GPU pays off
5. **GPU fast path** (`sigil-gpu`)
   - [x] Persistent device buffers; upload only changed cost/owner ranges (`shaders/prep.wgsl` base-grid + sparse `CellDelta` materialisation and incremental VRAM slot patching)
   - [x] Per-connection bounding-box windows (expand a sub-grid, not the whole board)
   - [x] Goal-directed expansion on CPU: A* (`WaveRequest::min_step`, Manhattan to the
         nearest target position), output identical to the full field — z80 32 s → 3.5 s
   - [x] Goal-directed expansion on GPU (pass-synchronised `WindowBound` heuristic + row/col interval trimming in `sweep.wgsl`, cell-for-cell identical to `WindowProblem::solve_sweep`)
   - [ ] Frontier/worklist or delta-stepping instead of full-grid Bellman-Ford sweeps
   - [x] **Batch many connections per dispatch**: the main multiplier — design in
         [ADR-0002](docs/adr/0002-batched-sweep-gpu-routing.md)
     - [x] CPU prototype: Jacobi PathFinder batches (`--batch`, `--batch-overlap`),
           directional-sweep solver with windows (`--backend sweep`)
     - [x] Window in `WaveRequest` (all solvers honour it; parity test covers it);
           grow the window of a net that stays in conflict (`--window-margin`)
     - [x] Smaller windows for big nets: per-connection window (`--connection-window`),
           growth cap (`--window-max-margin`), via clean-up on the whole grid
     - [x] WGSL: sweeps over many windows per dispatch (`shaders/sweep.wgsl`,
           `solve_batch`), router lockstep batches; identical to CPU, parity-tested
     - [x] More problems per dispatch: route a net's connections in parallel
           (connection-based routing, `--connections`): 2.4 → 39 problems per GPU call on z80
     - [ ] Connection routing keeps quality: Steiner sharing inside a net (z80 279 vias
           vs 221 with tree growth; m68k 219 vs 212)
     - [x] Row/column sweeps as parallel min-plus scans in workgroup memory, and dirty
           lines (only lines a cell of which another pass lowered are relaxed)
     - [x] Persistent device buffers (grow-only), one cost array + via penalty per
           problem instead of three step-cost arrays, distances/dirty flags set on the GPU
     - [x] Tried: worklists of dirty lines + indirect dispatch (branch
           `experiment/sweep-worklists`) — equal on windows, 10–20 % slower on whole-grid
           searches; not merged. Kept from it: 8 storage buffers (WebGPU default limit)
     - [x] Bounded sweeps on the GPU (A*-like pruning: skip cells whose distance + lower
           bound to the targets exceeds the best target found, plus `[lo, hi]` row/column
           interval trimming and per-round convergence freeze)
     - [x] Backtrace on the GPU (`shaders/trace.wgsl` fused into the sweep submit)
     - [x] Pick serial walk vs scan per line length (`walk_line_serial` for `len <= 48`)
     - [x] Batched via clean-up and lockstep pushing (`route_lockstep` in `cleanup_fixed`,
           `push_lockstep` in `shove::push_all`; exact 129-via parity with CPU on z80)
   - [x] CPU multi-threaded: nets of a PathFinder batch and via clean-up candidates on
         worker threads via an `Executor` from the front-end ([ADR-0006](docs/adr/0006-parallel-pathfinder-batches.md));
         default batch 16 + overlap, `auto` = CPU
   - [x] Parallel restarts *and* threads per attempt without oversubscribing cores
6. **Usable from day one**
   - [x] Desktop: open `.dsn`, live progress per PathFinder iteration, cancel, layer toggles, zoom/pan, save `.ses`
   - [x] CLI: `sigil route board.dsn -o board.ses`
   - [x] Desktop: open `.dsn` ✅, save `.ses` ✅, progress and stop ✅, layer toggles and zoom/pan ✅
   - [ ] Hook into the SolderDemon `route_card.py` / swarm flow in place of the Freerouting jar

## Phase 2 — Native KiCad

- [x] `.kicad_pcb` import (reuse the S-expr parser): footprints, pads, zones, keep-outs, net classes
- [x] Write routed `segment` / `via` back into `.kicad_pcb` (no DSN/SES round-trip needed)
- [x] Respect pre-routed copper and complete partly routed nets (ADR-0008)
- [x] Routing of a selection (ADR-0026)
- [ ] Rip-up of existing copper that is not locked
- [ ] Blind/buried vias, micro-vias

## Phase 3 — Quality

- [ ] Post-processing: shove/smooth, remove redundant bends, track merging
- [x] Roles of nets (`--intent`, `sigil intent`, ADR-0021): ground and power get wider tracks where there is room
- [ ] Roles: compare a language model with the name rules; ask for them in the desktop app and WASM
- [x] Differential pairs side by side (`sigil_router::pairs`, ADR-0022, only with `--intent`; `--no-pairs`)
- [ ] Length matching (meanders); pairs out of a BGA
- [ ] Fan-out for BGAs
- [ ] Gridless refinement of grid routes

## Phase 4 — Products

- [x] Desktop: progress and Stop button (ADR-0019)
- [ ] Desktop: proper UI framework, open/save dialogs
- [ ] Desktop: packaging/signing (macOS, Windows, Linux), `cargo tauri icon`
- [x] WASM: TypeScript types for the board JSON, progress callback, early stop
      ([ADR-0019](docs/adr/0019-progress-and-early-stop.md))
- [ ] WASM: publish npm package (CI)
- [ ] WASM: run in a Web Worker
- [x] KiCad plugin (ADR-0025): button, progress, stop, undo; `sigil route --remote`
- [ ] KiCad plugin: the IPC API instead of SWIG, the official repository; test on Windows, Linux, KiCad 8 and 9
- [x] CI: GitHub Actions (fmt, clippy, tests, wasm check)
- [ ] CI: desktop build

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
- 2026-12-12 — PathFinder (negotiated congestion) works. z80: 95/95 nets, 0 grid conflicts,
  367 vias, 9 922 mm, CPU 31.8 s (Freerouting: 210.8 s, 194 vias, 9 220 mm). GPU same result
  in 183.8 s. m68k-030-cpu 4-layer: 139/139, 478 vias, CPU 341 s. Two bugs found on the way:
  (1) area-based footprints over-reserved space → z80 infeasible; fixed with exact centre
  distances; (2) CPU step_cost ignored `via_penalty` — caught by the GPU parity test.
  Next: real DRC to validate, then speed (windows + A* + GPU batching), then via count.
- 2026-12-12 — Built-in DRC (real shapes + connectivity) and `sigil bench`. Validated on
  Freerouting's z80 SES: 0 violations / 0 unconnected — after modelling oval and round-rect
  pads (as bounding boxes they produced 107 false violations). It immediately showed the
  router's "0 conflicts" was not clean: z80 had 89 violations, 2 shorts (wide tracks and
  vias vs pads, wide-vs-wide, net-less pads without a ring, segments between cell centres
  cutting round pads). Fixed with per-net hard pad keep-outs (`via_penalty = INF`, a
  documented part of the cost model; GPU parity covers it). Now z80 95/95, DRC 0/0, 370 vias,
  9 736 mm, CPU 32.4 s / GPU 194.7 s; m68k 139/139, DRC 0/0, 405 vias, CPU 287.7 s.
  Next: speed (windows + A* + GPU batching), then via count (~1.9× Freerouting).
- 2026-12-12 — CPU A*: 94% of the time was Dijkstra. Heuristic = `min_step` × Manhattan to
  the nearest target position (≤ 256 distinct, else their bbox); consistent because every
  passable cost is ≥ `SCALE` (now enforced by the clamp). The search continues while
  f ≤ g* of the first target, so every equal-distance target and every cell on a shortest
  path is exact — the chosen target and backtrace match the full field (a randomized test
  shows that stopping at the first target breaks this). Output unchanged, pops 201 M → 44 M:
  z80 32.4 s → **3.5 s** (Freerouting 210.8 s), m68k 287.7 s → **13.8 s**, both DRC 0/0.
  The speed target is met on CPU; the north star now hinges on via count (370 vs 194).
  GPU is untouched and ~55× slower than CPU — it needs A*/windows/batching to be worth it.
- 2026-12-12 — Via count. Freerouting's z80 is strongly directional (F.Cu 92% horizontal,
  B.Cu 92% vertical of the axis-aligned length, plus ~29% diagonals); ours was 50/50. Added a
  preferred direction per layer to the shared cost model (`dir_extra`, CPU + WGSL, parity
  test covers it) and a via clean-up after convergence. Sweeps (`--wrong-way-cost`,
  `--via-cost`, `--cleanup-*`): a strong wrong-way cost *adds* vias (every L-turn needs one);
  0.5 is best. Defaults now via 30 / wrong-way 0.5 / 4 passes at 200. The sweeps also caught
  2 DRC violations: pads of two nets 0.22 mm apart (z80 U8) — the cell between them went to
  whichever ring was written first; overlapping rings are now blocked.
  Result: z80 **203 vias (+4.6%), 9 934 mm (+7.7%)**, DRC 0/0, CPU **6.0 s** (Freerouting:
  194 vias, 9 220 mm, 210.8 s) — the north star numbers are met on our DRC; the KiCad import
  is still to be checked by hand. GPU identical output, 248.9 s. m68k 405 → 191 vias, +5%
  length, 31.6 s (higher via cost makes A* explore more: 13.8 s → 31.6 s).
  Demo board: 16 → 26 vias (4 layers alternating H/V on a toy board).
  Next: KiCad import check, then 45° moves / bend cost, GPU A*.
- 2026-12-12 — Quality metrics (`sigil_core::quality`) and a gate in `sigil bench`
  (`--strict`, `--max-vias-ratio`, `--max-length-ratio`, default 1.1). z80 vs Freerouting:
  vias 1.046, length 1.077, bends 1.072 (2 299 vs 2 144), score 1.062, pass. Freerouting has
  2 738 mm of diagonal track (30%), Sigil 0 — the 45° work is where length will come from.
  Not yet exposed in the WASM API.
- 2026-12-12 — GPU design study + CPU prototype (ADR-0002). Prior art: GAMER (sweeps as
  prefix-min scans), InstantGR/FastGR (net batches), GPU FPGA routing (windows); no one
  batches negotiated detailed routing on a GPU. Our GPU loses because one search per call
  costs ~56 ms vs 1.3 ms for CPU A* (z80: 4 497 searches). Prototype on z80: Jacobi
  batches with "conflict pairs apart" need **85 sequential batches instead of 881 net
  reroutes**, same 16 iterations, DRC 0/0, 219 vias (+8 %), 9 962 mm; m68k **81 instead
  of 1 189**, 15 iterations, DRC 0/0, 213 vias (+12 %). Sweeps need ~21
  rounds per search (max 48) instead of hundreds of Bellman-Ford steps; windows average
  56 % of the grid (big nets span the board). Learned: ripping up the whole batch first,
  or letting conflicting nets share a batch, never converges; disjoint bounding boxes are
  safe but give ~1.5 nets per batch on z80. Default stays `batch 1` (output unchanged).
  Next: window in `WaveRequest`, then a WGSL sweep kernel over many windows.
- 2026-12-12 — Search window in `WaveRequest` (cost model: CPU, sweep, WGSL; GPU parity
  test has a windowed case). The router owns margin, growth and full-grid fallback
  (`--window-margin`), so backends agree: z80 GPU with `--window-margin 20 --batch 32
  --batch-overlap` = CPU exactly (85 batches, 219 vias, 9 962.2 mm, DRC 0/0, GPU 225 s).
  Windows need to grow for nets stuck in conflict (the detour test fails otherwise), but
  growth inflates them: mean window 56 % → 82 % of z80 (88 % when doubling). A* barely
  notices windows on z80 (203 vias at margins 10–40); m68k sequential margin 20: 230 vias
  vs 191, batched 213 as before. No fallback was needed on either board.
  Next: per-connection windows to shrink them, then the WGSL sweep kernel.
- 2026-12-12 — Per-connection windows: the box around the unconnected terminal nearest
  to the tree and its nearest tree cell, not the whole tree + every terminal. New bench
  field `pf_window_share` (mean PathFinder window / grid; the via clean-up now always
  searches the whole grid and is not counted). Margin 20, batches of 32, conflict pairs
  apart, all DRC 0/0 — z80: whole-net window 80 % / 219 vias, per-connection 37 % / 216,
  + cap 100 **19 % / 221**, + cap 60 12 % / 223 (24 iterations); m68k: 82 % / 213,
  19 % / 219, **12 % / 212**, 7 % / 221. Learned: a windowed via clean-up cannot find
  via-free detours (m68k 301 vias with cap 60 → 221 once the clean-up uses the whole
  grid). Recommended preset for the GPU path: `--window-margin 20 --connection-window
  --window-max-margin 100 --batch 32 --batch-overlap`. Defaults unchanged.
  Next: the WGSL sweep kernel over many windows (ADR-0002).
- 2026-12-13 — WGSL batched sweep kernel (`sigil-gpu::sweep`, ADR-0002): one dispatch per
  pass (rows, columns, layers) over every window problem of a batch; `WindowProblem`
  (`sigil-router::window`) is the self-contained snapshot a net sees (own copper removed,
  own bans lifted) plus a local backtrace equal to the grid one. The router routes a batch
  in lockstep when the solver is `batched()` (GPU by default): identical routing to the
  one-net-at-a-time loop (test with the CPU sweep reference), GPU field = CPU field
  (parity test incl. a 48-round maze). z80 default on GPU **80.8 s (was 248.9 s)**, same
  203 vias; with the window/batch preset GPU 39.7 s vs CPU 6.4 s, identical 221 vias.
  Why still slower than CPU A*: **1 556 GPU calls for 3 667 searches (2.4 per call)** —
  a net's connections are routed one after another, so a batch waits for its biggest
  net; each call costs ~10 ms (rows walked by one thread each, ~33 rounds, host flag
  reads). Next: connection-based routing for parallelism, parallel scans, persistent
  buffers.
- 2026-12-13 — Connection-based routing (`RouteOptions::connections`, `--connections`,
  ADR-0002): a net's pads are split along a Manhattan MST and all 2-pin connections of a
  batch are searched in one `solve_batch`; PathFinder still negotiates nets. Lockstep =
  sequential stays exact (test covers it), CPU = GPU on both boards, DRC 0/0. z80 preset:
  **133 GPU calls instead of 1 556 (39 problems per call)**, 9× fewer sweep rounds — but
  GPU only 40.1 → 34.7 s, because the kernel is now the bottleneck (11.8 s of 13.6 s
  PathFinder time, 2.1 ms per round: one thread walks a whole row). Quality cost: z80 279
  vias / 10 857 mm / 29 iterations vs 221 / 10 140 / 18; m68k 219 vs 212. Default
  unchanged. Next: parallel min-plus scans in the kernel (now worth it), batched via
  clean-up (~900 of 1 037 GPU calls with connections), Steiner sharing for connections.
- 2026-12-13 — Sweep kernel: rows/columns are min-plus scans in workgroup memory (one
  workgroup per line, operators x ↦ min(x + c, d), 256-cell tiles), and lines are relaxed
  only when *dirty* (a cell lowered by another pass since their last relaxation; source
  lines start dirty). Every round leaves exactly the field of the full sweep: parity test
  (now with 600-cell lines) and identical routing on z80/m68k. GPU z80: default 80.8 s →
  **38.0 s**, preset 40.1 → **21.3 s**, preset + connections 34.7 → **20.6 s** (PathFinder
  only 13.6 → 10.0 s); m68k preset + connections 180.7 → 117.6 s. Learned: the old kernel
  was memory-bound, not latency-bound (~11 G cell relaxations/s) — dirty lines are the
  main gain; scans alone were mixed (faster on long lines, slower on short windows:
  serial + dirty gives 8.6 s vs 10.0 s on connections, 55 s vs 38 s on the default).
  8.2 of the 10 s are inside `solve_batch`, ~62 ms per call: per-call buffers and ~10 GB
  of cost/field traffic through the host. Next: persistent buffers + delta uploads,
  backtrace on the GPU, batched via clean-up. CPU A* is still 4.4–6.5 s.
- 2026-12-13 — Persistent GPU buffers. A probe of `solve_batch` (z80, connections,
  PathFinder only) showed prep/upload 2.0 s, kernel loop 6.0 s, readback 0.3 s — the
  kernel dominates, not transfers, so the GPU backtrace was dropped for now. Done:
  `WindowProblem` holds one cost array + via penalty (+ per-layer direction extras and the
  via cost) instead of `ch`/`cv`/`cz` — step costs are computed on the fly, CPU and WGSL
  alike; device buffers persist and only grow (power of two), problems are written
  straight into them, distances and source dirty flags are set by two small kernels.
  Parity test now also makes a second, smaller call on the same buffers. Routing
  identical. GPU z80: default 38.0 → **28.9 s**, preset 21.3 → 17.3 s, preset +
  connections 20.6 → **16.5 s** (PathFinder only 10.0 → 7.7 s; CPU 5.0 s); m68k preset +
  connections 117.6 → 90.0 s. Learned: an idle round (nothing dirty) still costs ~0.28 ms
  in dispatches over every line; with ~43 rounds per call that is ~25 % of the kernel
  time. Next: per-round cost (worklists of dirty lines, indirect dispatch), batched via
  clean-up, Steiner sharing for connections.
- 2026-12-13 — Per-round cost, a negative result. Worklists of dirty lines with indirect
  dispatch (a one-thread `prepare` turns each list into the next pass's dispatch; lists
  empty = converged) make idle rounds nearly free and cut host round-trips, but in an
  alternating A/B on z80 they are equal on windowed batches (conn PathFinder 7.6–7.8 vs
  7.6–8.6 s) and clearly slower on whole-grid searches (default 31.9–34.3 vs 28.3–29.2 s):
  the extra dispatches and global atomic list counters cost more than the flag checks
  they replace. Kept on `experiment/sweep-worklists`. Merged instead: the three dirty
  flag buffers are one, so the kernel binds 8 storage buffers (WebGPU's default limit;
  it was 10) — neutral in speed. Learned: run-to-run noise on these benches is up to
  ~10 %, so speed claims need back-to-back A/B runs. GPU time is now the relaxation work
  itself; next GPU lever is pruning it (bounded sweeps), not overhead.
- 2026-12-13 — 45° steps (`--diagonal`, `--diagonal-cost`, ADR-0003). Cost model: an
  8-neighbourhood with `c + ⌊29c/70⌋` per diagonal step, no corner cutting (proves pad
  keep-outs hold for diagonals without bigger rings), footprints widened to
  `√(d² + p²/2)` next to diagonal steps, octile A*. GPU solvers refuse diagonal requests
  (tested) until the WGSL has them. Every z80/m68k run with diagonals is DRC 0/0 — the
  geometry holds. Quality is mixed: z80 length −6…−10 % (down to 8 882 mm, below
  Freerouting's 9 220) but vias +6…+80 % and more bends; best balance cost 1.0 with 80
  iterations: 216 vias, 9 371 mm, score 1.065 vs 1.062 without; m68k −6 % length, +16 %
  vias. Learned: widening *every* via footprint "to be safe" wrecked routing even without
  diagonals — the diagonal side's own widened footprints already cover it; and without a
  bend cost equal-cost paths become staircases. Default unchanged. Next: bend-aware
  search, then 45° by default and on the GPU.
- 2026-12-13 — Bend cost (`--bend-cost`, ADR-0004): CPU A* on (cell, direction) states —
  axis on the orthogonal grid (3 per cell), 8 directions with 45° (9); a via keeps the
  direction (resetting it made vias a free turn and added vias). Tested against an
  independent Dijkstra over compass directions. Also a radix heap in the CPU A*: default
  z80 6.1 → **3.9 s**, m68k 31.6 → **19.3 s**, identical routes. Effect of the bend cost:
  bends −30…−50 % on z80 (1 533 at cost 1 vs Freerouting's 2 144), −26…−43 % on m68k,
  length about the same, ~2× slower. Vias are *noise*: 177 (score 1.002) at cost 1, but
  233 at 0.8 and 189 at 1.2; m68k +3…+11 %. So opt-in, default unchanged. With 45°
  steps it is ~60 s and no better. Learned: via counts move ±15 % with tie-breaking
  alone — single-run via comparisons with Freerouting (203 vs 194) are inside that
  noise; a direction-aware heuristic pruned nothing (turns are cheap next to paths).
  Next: reduce via noise (multi-order runs), a geometric post-pass for 45°.
- 2026-12-14 — Priority set by the owner: routing quality and speed first (beat
  Freerouting on both); integration (KiCad import check, SolderDemon hook) can wait.
  Optimisation by restarts: `RouteOptions::seed` scales each net's half-perimeter by a
  seeded factor in [1/√2, √2] before ordering (0 = old order, output unchanged);
  `optimize::variants` gives attempt 0 = the base options, then seeds 1, 2, … with a bend
  cost of 1 on every other one (CPU only); `quality::best` keeps clean results first,
  then the lowest score against the first clean one. CLI `--attempts/-a N`, `--jobs/-j`
  (threads; `--backend auto` means CPU there). z80, 10 attempts on 10 cores: **188 vias
  (Freerouting 194), 9 984 mm (+8.3 %), score 1.026 (was 1.062), DRC 0/0, 11.8 s**; 20
  attempts found nothing better (23 s). m68k, 10 attempts: the default order was already
  best (191 vias), 70 s. Learned: parallel attempts run ~1.5× slower each (5.7 vs 3.9 s:
  shared memory bandwidth / efficiency cores); restarts lower vias but not length — the
  remaining gap is length (+8 %) and bends, i.e. Freerouting's 30 % diagonals. Next: a
  geometric post-pass (45° corners, straighten staircases, merge segments).
- 2026-12-14 — Octilinear post-pass (`sigil_router::smooth`, ADR-0005, default on,
  `--no-smooth`): chains of a net between fixed points are rewritten with 45° shortcuts
  and chamfers, checked on real shapes by the new `drc::ClearanceIndex` (same distances
  as the DRC). First version broke 18 connections on z80: paths that cross an own pad
  off its centre; now points inside own pads are fixed and a chain must keep touching
  the same pads (tested). z80 default: **9 340 mm (+1.3 %), 1 404 bends (Freerouting
  2 144), 203 vias, DRC 0/0, 4.0 s CPU / 30.8 s GPU, identical**; `--attempts 10`: 188
  vias, 9 358 mm, score **0.992** — better than Freerouting on the score — in 11.9 s.
  m68k: 26 664 mm (−4.7 %), 191 vias, DRC 0/0. Next for quality: the length left is
  PathFinder's detours; via count is where the score moves most.
- 2026-12-14 — Vias, re-tuned with the post-pass on. Via cost 20…70 with 10 seeds each:
  the *mean* score barely moves (1.016–1.042; 20 is worse), only the best-of spread does
  — so the knob is seed noise, not a lever. Wrong-way 0.25/1.0 is clearly worse than 0.5.
  Kept: (1) clean-up also accepts the same vias with a shorter grid path and visits nets
  without vias (`RouteOptions::cleanup_length`, default on): z80 mean score over 10 seeds
  1.027 → 1.020, default run 203 → 199 vias; m68k neutral (192 vs 191), +1 s. (2)
  Attempts cycle the via cost ×1, 4/3, 3/2, 11/6 in pairs (wider spread). z80 `-a 10`:
  **182 vias, 9 441 mm, score 0.981** (was 0.992), 14.4 s; `-a 20`: 181 vias, 9 286 mm,
  **0.970**, 29 s. m68k `-a 10`: **183 vias, 26 147 mm** (was 191 / 26 664), 79 s.
  Default z80: 199 vias, 9 359 mm, score 1.020, 3.9 s CPU, 30.2 s GPU, identical.
  Learned: the remaining spread is PathFinder's order sensitivity; a clean-up that can
  move neighbours is the next structural lever for vias.
- 2026-12-14 — Speed on m68k (19–20 s per run). Breakdown: PathFinder 14.8 s (iterations
  1–8 reroute nearly every net: 130 → 82), via clean-up 5.4 s, smoothing 0.06 s; a
  profile puts ~80 % in the CPU A* itself (`solve_sync`, `step_cost`, heuristic,
  neighbours). Kept: the CPU solver reuses its distance arrays (`WavefrontSolver::recycle`,
  `DistanceField::touched`) instead of filling 8 MB per search — identical routes, ~3–5 %
  faster alone, parallel attempts m68k 6×: 60 → 52–54 s. Also CLI `--present-factor`,
  `--present-growth`, `--history-factor`. Tried and dropped: faster congestion growth
  (growth 2 / factor 1: −30 % time but +6 % vias over 6 seeds); g stored in heap entries
  and a sorted nearest-target scan in the heuristic (both identical output but *slower*
  on Apple M5: the plain loop over ≤ 256 points vectorises, wider heap entries cost more
  than the saved heuristic); revisiting only nets near changes in the clean-up (0.3 s:
  m68k buses span the board). Learned: parallel attempts are slower each mostly because
  6 of the M5's 10 cores are efficiency cores, not memory. Single-run speed is now bound
  by the number of A* pops; next levers are parallel PathFinder within a run (threads
  over conflict-free batches) or fewer pops (tighter heuristic), not micro-tuning.
- 2026-12-14 — Parallel PathFinder (ADR-0006). First tried exact speculation in the
  classic order (route the next W nets at once, keep a result only if its A* touched no
  cell changed by the nets committed before it — exact, a mutation test proves the check
  matters): correct but 33–85 % rejected and slower than one thread, because a search
  touches ~10 % of the grid. Kept instead: Jacobi batches on worker threads (each with
  its own grid/congestion copy, synced by replaying committed footprints), exactly equal
  to the one-thread batch loop, plus grouped via clean-up (8 candidates against one
  state, accepted in order with the usual checks; thread-count independent). Defaults
  now batch 16 + overlap: same mean quality over 8 seeds as one net at a time (z80 199.6
  vs 196.8 vias, m68k 193.4 vs 194.6). `auto` backend = CPU (GPU: z80 34 s, m68k 203 s,
  identical output). z80 default **2.2 s**, m68k **9.3 s** (was 3.9 / 19.6), DRC 0/0;
  `-a 10`: z80 **181 vias, 9 203 mm, score 0.966** (14.9 s), m68k **162 vias** (84 s).
  Seed 0 happens to be a weaker draw now (z80 213 vias) — single-run via counts are
  noise; use `-a` for quality.
- 2026-12-14 — Priority is now "safe to order" first, then quality, then speed. DRC gained
  manufacturability checks (ADR-0007). They found real defects the old DRC passed: m68k
  had a track 0.2 mm from the edge and two same-net vias 0.2 mm apart (drills overlap:
  a one-cell jog on In2 between two layer changes); z80/m68k had doubled segments and
  45° T-joints from the smoothing pass (it checked angles only inside a chain). Fixed in
  the router: true-distance edge margins (tracks, vias, wide tracks), `vias::merge_close_vias`,
  smoothing checks angles at chain ends with real pad shapes. Freerouting's z80 passes all
  checks; Sigil now 0/0/0 errors/0 warnings on 30 runs. Cost: m68k `-a 10` 177 vias (was 162).
  Next quality levers: power-net handling (width, short decoupling paths), DFM (teardrops,
  pad entry), evolutionary search over net order + cost weights in place of `--attempts`.
- 2026-12-15 — Keep-outs and existing copper (ADR-0008). Both were ignored silently: a
  keep-out on z80 got 114 wires in it with a clean DRC, a foreign track on the demo board 16
  shorts. Now hard obstacles in grid, via/wide bans, post-passes and DRC; partly routed nets
  are completed from their copper. Reference boards: identical output. Checked: 12 random
  keep-outs on z80 and m68k (all nets, DRC clean, GPU = CPU on z80); z80 with ~30 % of the nets
  of Sigil's own result ripped out (3 seeds: all nets, clean). With Freerouting's off-grid
  copper kept: 30 % of the nets kept → all routed; 90 % → 10/12 (11/12 at pitch 0.1); never a
  violation. Learned: gaps between off-grid tracks at minimum spacing often have no free
  grid cell. Next: check the SES in KiCad, planes, more and different boards.
- 2026-12-15 — `engine.rs` (2 582 lines) split into `engine/` by stage: options, nets,
  congestion, negotiate, search, lockstep, workers, cleanup, geometry, tests;
  `Router::route` now only runs the stages. Code moved, not changed; the public API is the
  same. Output byte-identical on z80 (default, 1 thread, `--batch 1`, `--connections`,
  `--diagonal --bend-cost 1`), m68k and the demo board (sweep, GPU).
- 2026-12-15 — One way to search a net: `Congestion::lift` / `put_back` show the board as a
  net sees it, and `Router::search_net` (lift → search → put back, nothing committed) is
  used by the PathFinder loop, the workers and the clean-up; only lockstep lifts by itself,
  to extract its windows. `install` now also removes the old copper. Output byte-identical
  in 13 runs: z80, m68k, demo; batches and `--batch 1`, windows, connections, sweep, GPU.
- 2026-12-15 — WASM `auto` = CPU, like the CLI and desktop. First browser timing (desktop
  app's browser pane, M5, in a Web Worker): z80 CPU 7.7 s (one thread), WebGPU 41.9 s; demo
  0.54 / 0.63 s; same routes from both, 0 violations, 0 unconnected.
- 2026-12-15 — Fine-pitch escapes (ADR-0009), found by routing third-party boards (the
  fixtures of the Freerouting repository). DAC2020 bm01 63 → 99 / 99 nets, 6 → 0 violations,
  1.2 s; z80 and m68k byte-identical; GPU = CPU on bm01. SES import into KiCad 10 checked on
  z80 and m68k: 0 clearance errors, 0 unconnected; 6 starved thermals on z80 (GND zone is
  not in the model), 1 edge error on m68k. Comparison on the M5, DSN only: Freerouting 2.6.0
  z80 69 s / 169 vias, m68k 737 s / 298 vias; fastroute 0.2.0 z80 117 s / 189, m68k 600 s / 291;
  Sigil 2.4 s / 220 and 9.3 s / 215, `-a 10` 15 s / 181 and 81 s / 177. With the board's rules
  given, fastroute gets z80 to 150 vias. Next: the open items under "Model correctness".
- 2026-12-15 — Copper planes (ADR-0010). `(plane …)` was dropped: signal tracks went across
  power layers and GND was joined by tracks. Now: no tracks on plane layers, each pad goes to
  its plane by the nearest via, the DRC computes the real fill (KiCad's default gaps and thermal
  spokes), and nets cut off by foreign vias are rerouted. Vias now avoid small SMD pads on every
  board (tairakb 71 → 0 in pads, Protein ~70 → ~2, same routability within noise). z80 and m68k
  copper identical; 4-layer fixtures −20…−30 % length; GPU = CPU on two plane boards. Also fixed: a
  panic in `smooth` on chains that return to a point (4 of the Freerouting fixtures). Judged
  by KiCad 10 on m68k with GND / +5V planes inside (two signal layers left, a hard case):
  `-a 10` 139/139 nets, 0 unconnected in both DRCs, 8 starved thermals; single seeds are
  often not complete. Learned: our first version said "0 unconnected" where KiCad found 10 —
  the DSN has no zone settings, so the fill must assume KiCad's defaults. KiCad also reports
  10–20 edge errors there: its board asks for more than our 0.3 mm edge clearance, which the
  DSN does not carry either. Next: edge clearance as a CLI option, open items above.
- 2026-12-15 — Clearance between net classes (ADR-0011), `--edge-clearance-mm`, and a way to see
  whether a change is general: `scripts/corpus.py` runs 199 boards of the Freerouting
  repository, split into dev and holdout by a hash (holdout: totals only, never tuned on; not
  quite untouched, some of these boards were run before the split existed). Both runs, old →
  new: dev 1 902 → 1 738 violations, 9 boards better, 1 worse; holdout 3 better, 0 worse; z80
  and m68k byte-identical. The worse one, Issue039, is noise: over 16 seeds 10.7 → 11.2 open
  nets, 3.0 → 0 violations. What the router itself adds now: no clearance violation on any
  board; via rings too small on 3 dev boards, as their padstacks say. KiCad 10 on m68k with
  `--edge-clearance-mm 0.5`: 0 errors (was 1 edge error), also with `-a 10` (175 vias). GPU = CPU on
  Issue217. Sobering: only 85 of 113 dev and 50 of 74 holdout boards are complete without a
  new fault, while z80 and m68k have been perfect for days. Next: the incomplete boards.
- 2026-12-15 — The incomplete boards (ADR-0012). Two causes explained most of them. `present`
  grew without a bound, so after ~30 iterations every conflict cost the same and history no
  longer counted; and one closed pad or one conflict threw away whole nets, on both sides. Now
  `present` stops at 300, nets are routed in pieces, and a conflict that stays costs one connection.
  Also: zero-slack pin rows (0.4 mm pitch), neck-down to the default width, pads over the edge.
  Old → new, 113 dev boards: 1 731 → 384 open connections, 58 → 64 clean, 22 better, 0 worse;
  74 holdout: 1 940 → 821, 37 → 39 clean, 15 better, 0 worse; with
  `--seed 1` the same picture (1 734 → 395, 1 851 → 804, none worse). z80 and m68k byte-identical,
  same speed; GPU = CPU on three of the incomplete boards. "Clean" counts faults that came with
  the files, so it moves little. About 290 of the 384 cannot be routed as the files are (parts
  off the board, overlapping pads) or need panel support. Learned: neck-down showed that smoothing gave a
  whole chain the width of its first track (fixed). Next: what is left on dev is Issue103 (28),
  RoyalBlue54L (23), and a few each on bm05, bm10, bm11, Box0.
- 2026-12-15 — Nets push each other aside (ADR-0013, `engine::shove`, `--push-passes`), in the
  clean-up and for connections given up to a conflict. Mean vias z80 216 → 173 (7 seeds), m68k
  204 → 161 (4 seeds); `-a 10`: z80 **154 vias, 9 311 mm, score 0.902** (24 s), m68k **146 vias**,
  26 611 mm (118 s; length +1.6 %). Corpus, seeds 0 and 1: dev −11 / −9 % vias, 5 and 9 boards better,
  0 worse; holdout −5 / −5 % vias, 2 and 0 better, 0 worse. All DRC clean, GPU = CPU on z80 (SES
  byte-identical), 1 thread = 10. Price: single runs ~1.5× slower (z80 3.9 s, m68k 14.4 s).
  Learned: repair only the paths in the way, not the pushed net; the price of foreign copper
  decides everything (too low: every move fails at the limit). The first version made one holdout
  board worse in each seed: presumably moved vias that cut planes, since the router itself saw nothing
  missing; the clean-up now checks that and falls back. Open connections hardly moved (dev 356 → 353):
  the conflicts were only a small part of them, the rest are pads without any way out. Not checked:
  KiCad's DRC on the new results, time in the browser. Next: those pads, time on boards that stall.
- 2026-12-15 — Pads that could not be left (ADR-0014). The entry above was partly wrong: Box0 and
  complex_hierarchy failed because an outer `power` layer without a plane was closed to tracks, and
  RoyalBlue54L largely because KiCad writes rounded pads up to 1 µm too large. Both fixed in the
  import. For the rest, escapes can now go around corners, and rows of pins are solved from
  one end. Open connections, seeds 0 and 1: dev 353 → 325, 382 → 352 (12 and 11 boards better, 0 and
  2 worse: Issue039 0 → 1, CM5 complete but with 16 more DRC errors); holdout 725 → 662, 725 → 660
  (7 and 7 better, 1 and 0 worse). Corpus time +7 / +5 %. New opt-in `--neck-width-mm`: bm11 8 → 0 at
  0.15 mm. z80 stays clean; mean vias 173 → 176 over 7 seeds (4 seeds the same, 3 up), not looked
  into. Learned: look at each failing pad before naming the cause. Open: bm11 has a `WeakConnection`
  without the neck width (it had before, too). GPU = CPU on z80 and bm05 (SES byte-identical). Not
  checked: KiCad's DRC, time in the browser. Next: boards that stall, planes on signal layers.
- 2026-12-15 — Faster with the same copper (ADR-0015): a net's next search continues the last one,
  the A* bound knows about layers, footprints are worked out in rows. Same counts and
  length on every corpus board with seeds 0 and 1, none over 20 % slower; time dev −41 / −33 %, holdout −30 / −37 %. z80
  4.0 → 3.1 s, m68k 14.2 → 10.5 s, Issue420 49 → 14 s, LogicBoard 58 → 25 s. z80 byte-identical on
  1 and 10 threads and on the GPU. Issue103, the reason to start, only went from 132 to 108 s: it does
  not converge, and the batches wait for their longest net. Learned: a scan over the targets that
  no longer vectorised cost more than the search it served. Not checked: time in the browser.
  Next: planes on signal layers; four dev boards that end in an error (Issue070, two Issue289,
  Issue721).
- 2026-12-15 — KiCad 10's DRC on the last three changes, now scripted: `scripts/kicad_check.py`
  (a deliberately broken board shows that it finds clearances, shorts and open connections). 19 KiCad
  boards; for 16 of them also the version before ADR-0013, seeds 0 and 1. No regression: as many
  or fewer open connections (watchy 34 → 15, tigard 29 → 6; worse only in single runs: elsoff 10 → 13,
  rosco_m68k 2 → 3, the latter from the bug below), fewer vias on
  most. z80 and m68k: 0 open, 0 clearance errors, also with `-a 10`. Fixed: KiCad writes pins of a component with a
  hyphen in its name as `"J3-X1"-3`, which was read as two tokens; such pins were left out
  without a word, so our DRC said "0 unconnected" where KiCad found 3 (rosco_m68k) and 1
  (coldfire). Both are complete now, and a pin that is not found is logged. Still open, both
  older than the last three changes: starved thermals on 8 boards, and cut-outs (above). Not in
  the DSN, so out of reach until Phase 2: text and graphics on copper (sonde_u, flat_hierarchy,
  esp_prog, watchy) and KiCad's hole clearance and minimum ring (elsoff). Not run: the corpus
  (the fix only touches quoted pin names; z80 and m68k are byte-identical).
- 2026-12-15 — Thermal spokes (ADR-0016). Our count of starved pads had little to do with KiCad's
  (z80 33 vs 11, 4 the same): round pads have diagonal spokes, neighbours share them, tracks
  count, islands do not. Now it follows KiCad's source, and a last step adds spokes and bridges.
  KiCad, 8 boards, 3 seeds: 192 → 126, nothing else new; z80 only 39 → 33. Corpus, seeds 0 and 1:
  same open connections, violations, errors and vias, 0 boards worse, length +0.02–0.03 %, warnings
  dev −34 / −35, holdout −9 / −12. z80 and m68k in `examples/` byte-identical. rosco_m68k with two
  `--plane-layer`s, 16 seeds: open connections 2.75 → 1.9 on average (three seeds alone had looked
  worse), our count equal to KiCad's in all runs looked at. Learned: a cost for tracks on spokes
  does nothing; islands are the problem. Not checked: time in the browser. Next: full zones on inner
  layers recognised as planes (v9958video: 0 starved instead of 4–8), then pours as connections.
- 2026-12-15 — Full zones on inner `signal` layers are used as planes (ADR-0017): they connect
  their nets, and tracks there cost 10 cells more instead of being forbidden. Closing the layers
  was worse (RoyalBlue54L 8–10 → 23–27 open). Corpus, seeds 0 and 1: open connections dev
  347 → 346, 352 → 352, holdout 737 and 727 unchanged, 0 boards worse; vias +3 % dev, +0.2 %
  holdout; time +27 / +19 %. Tracks in the zones −90 % and more on most boards. z80 and m68k
  byte-identical. KiCad, 4 boards, 3 seeds: 0 open, starved thermals 79 → 31, but 10–20 new
  `hole_to_hole` errors on rosco_m68k (fixed in the next entry). Learned: the post-passes cut zones, too. Not
  checked: elsoff in KiCad (stopped for time), real boards on the GPU, time in the browser.
- 2026-12-15 — No vias at the holes of through-hole pads of their own net. KiCad, rosco_m68k,
  3 seeds: 10–20 `hole_to_hole` errors → 0, no other errors, 0 open. z80 and m68k the same on 4 seeds.
  Corpus, seed 0: open connections dev 346 → 346, holdout 737 → 737, vias −0.2 % / same; two dev boards worse
  (Issue022 0 → 1 open, over 4 seeds 3 → 5; RoyalBlue54L one less open but 2 errors, the same on
  seeds 1 and 2). Our DRC still cannot see such faults. Next: pours on outer layers.
- 2026-12-15 — Pours on outer layers as connections: tried and dropped (ADR-0017). 11 boards, 3 seeds:
  up to 25 % less track, but more vias (flat_hierarchy 0 → 10, m68k-gpio 59 → 100), no fewer
  starved pads, and on z80 mostly incomplete, so routed twice. Found on the way and fixed: a
  net that its planes join completely was dropped from the routing, so nothing repaired it when
  other nets cut the plane. No effect on the corpus (seed 0) or on three boards in KiCad (seeds
  0 and 1): identical results. Next: the four dev boards that end in an error; moving the tracks that
  close islands.
- 2026-12-15 — The four dev boards that ended in an error are all from EasyEDA: it writes `(PCB`,
  lengths in units of 10 mil that it calls mil, `clear` for `clearance`, and one `rule` per value.
  All are read now; no other corpus board has these. Issue070, Issue721 and Issue289 FHT-VGA (6 layers,
  747 connections, 50 s) are complete with no new violations; Issue289 FHT-8086 leaves 80 of 637 open.
  Of six more such files in holdout, three load and three still end in an error (not looked at), so corpus
  totals change from here on. Not done: sessions that EasyEDA can read back.
  Next: FHT-8086, then moving the tracks that close islands.
- 2026-12-15 — The grid starts where its lines meet most narrow gaps between pins (ADR-0018). Found on
  FHT-8086: 13 nets had no way out because no line ran along the board edge. 80 → 75 open there (4
  seeds). Corpus, seeds 0 and 1: open connections dev 324 → 321, 325 → 317, holdout 712 → 701,
  710 → 703; bm05 and bm10 complete; vias dev +1.3 / +0.5 %, holdout −0.9 / −4.4 %. z80 unchanged,
  m68k clean on 4 seeds, mean vias 159 → 168. Learned: the rest of FHT-8086 is lack of room (89 nets over
  a line with room for 102 tracks); Freerouting 2.4.1 had 273 open and 1 122 violations there
  after its first pass (12.5 min, then stopped). Not checked: KiCad's DRC, time in the browser.
  Next: moving the tracks that close islands.
- 2026-12-16 — Copper islands that foreign tracks close get a via to the net's copper on another layer
  (ADR-0016), instead of moving those tracks as planned: simpler, and no other net changes. KiCad, 12
  boards, 3 seeds: starved thermals 116 → 54 (z80 21 → 9), 0 open, nothing new; vias +9 %. Boards not looked
  at before: 35 → 30 (13 boards, seed 0) and 14 → 8 (12 boards, seed 1), vias +3 %, but Rosco_Hat_RAM with
  a few more hole errors: its net class has a bigger via than our model knows. z80 and m68k in
  `examples/` byte-identical. Learned: KiCad reports some pads that have only isolated islands, and we
  found no rule for which; `sigil drc` uses default zone gaps, so its errors are not those of `bench`.
  solderdemon_m68k-030 takes 265 s and does not converge: leave it out of routine runs.
  Corpus, seed 0: same open connections, violations and time; starved pads dev 39 → 32, holdout 13 → 10;
  vias +0.2 / +0.1 %; one dev board with one error more (CM5, the ring of the new via, as on all its
  vias). Keep the corpus out of temporary folders, they get cleaned. Next: via size per net class.
- 2026-12-16 — Via size per net class (`use_via`; ADR-0011). Until now every net got the board's first via, and
  KiCad drilled it as the class says. KiCad, old → new: Rosco_Hat_RAM (3 seeds) hole errors 6 / 4 / 2 → 0,
  elsoff (seed 0) 111 `annular_width` and 65 `hole_clearance` → 0, open connections 9 → 10; flat_hierarchy, where
  no via is needed, as before. GPU = CPU on Rosco_Hat_RAM; z80 and m68k in `examples/` byte-identical. Corpus, seed 0:
  19 files have classes with another via; the only change in open connections, violations or errors is
  Issue039 0 → 1 open, over 8 seeds 3 → 2. Three boards ran into the corpus time limit because other work ran at
  the same time; alone they are byte-identical. Not checked: elsoff on more seeds, time in the browser.
  Not read: vias that a file names by `via_rule` instead of `use_via` (4 corpus files mention it).
  Next: boards that do not converge (Issue103).
- 2026-12-16 — Boards that do not converge: nothing gained, no code changed. Issue103 (mostly seeds 0 and 1; today
  96–119 s, 30 / 17 open connections). Stopping early when the trend says hopeless: a third of the time, but 26 / 35 open, and
  RoyalBlue54L loses 2 in both seeds. Rerouting only the connections in conflict: half of the searches, the same time (86–123 s),
  18–41 open. Search windows: 72–136 s, 28–43 open. Batches of 32 or 64 from iteration 25: 67–116 s, mean of 3 seeds 26 → 39 and 36 open.
  Search from both ends (counted, not built; seed 0): late in the negotiation 72 M cells instead of 64 M. Where the time goes: 99 % of an
  iteration are searches; late ones take 8 times as long as the first ones (168 k heap pops instead of 24 k), since
  a net looks far around before it accepts a conflict; and batches wait for their longest net (75 ms, when an even split over 10 threads
  would be 33 ms). Learned: one seed misled us twice (the early stop looked like a pure gain); profile before sweeping options.
  Next: cut-outs inside the board.
- 2026-12-16 — Cut-outs inside the board keep the edge clearance (`Keepout::cutout`, read from files of KiCad, which
  also writes mounting holes drawn on `Edge.Cuts` that way). KiCad, seed 0: solderdemon_6502-badge 3 `copper_edge_clearance`
  errors → 0; m68k-audio, z80-audio, 6502-handheld the same as before; Watchy still 10 open and a few shorts, not from this.
  The 24 corpus files with cut-outs, seed 0, new DRC on both results: copper too close to an edge dev 80 → 0, holdout 17 → 13,
  and those 13 came with the files. Open connections: holdout same; dev 34 → 37, all Issue022, which over seeds
  1–3 has 5 → 3. Other files route as before by construction; z80 and m68k byte-identical. Not checked: KiCad on more
  seeds. Next: starved thermals that are left, or the inner loop of the A*.
- 2026-12-16 — Starved thermals (ADR-0016): KiCad's rule for islands is clear now (one track that counts makes it
  ignore all spokes into islands), our fill finds the spokes that it missed between close tracks, and a last step
  cuts tracks or lays one into the island. KiCad, 24 boards, seeds 0 and 1: 47 → 27, vias +0 %, nothing new; z80 (3 seeds)
  9 → 2, 6502-handheld (seed 0) 5 → 0. z80 and m68k in `examples/` byte-identical. Corpus, seed 0: differences in open
  connections and edge errors are those of the cut-outs (previous entry), a few conflict-bound boards aside; our own DRC
  reports more starved pads there (dev 32 → 48, holdout 8 → 6), because it sees more spokes. Learned: exact geometry for the
  ends of spokes is not better than the samples. solderdemon_m68k has text without a net on the top layer, which the DSN does
  not carry, so KiCad reports 1–3 clearance errors or shorts there. Next: route a real board with Sigil instead of
  Freerouting.
- 2026-12-16 — First real board against the routing it has: solderdemon_6502-handheld (2 layers, 116 nets, power nets 0.4 mm
  by a class added to the DSN, as the project's own flow does). `-a 20 --via-cost 120`: 102 s, 0 open, nothing new in KiCad's DRC,
  222 vias, 14 538 mm. Freerouting 2.4.1 (`via_costs=120`): 392 s, 156 vias, 14 190 mm. Defaults, one attempt: 6 s, 276 vias, one
  starved thermal. Settings alone do not close the gap (3 seeds each: via cost 30 → 120 gives 278 → 252 vias; more clean-up
  passes nothing; a higher clean-up via cost is worse). Next: why signals need more vias here.
- 2026-12-17 — Quality before speed (the owner's call). Fewer vias: the pushing passes differ in the price of foreign copper, move
  single vias, take moves that gain nothing yet, and lay the tracks around a via again all together (ADR-0013, update); attempts
  try via costs up to 4×. Starved thermals: cuts and short tracks on another layer, doubtful spokes do not count, attempts with
  starved pads come last (ADR-0016). `scripts/kicad_check.py`: rule areas that only keep pours out were exported by KiCad as full
  keep-outs; now they are windows in the planes (roscram01: 3 open → 0, 61 → 24 vias). `--tries N` lets KiCad pick the best of N.
  Results, all against 28e11ec: 24 KiCad boards, seed 1: 1832 → 1342 vias, open 3 → 0, starved 16 → 12. Six boards that had some, with
  `--tries 8`: five clean, z80-lite 1 left. handheld: 189 vias (162 on signals; Freerouting 156 and 154), 14 288 mm, no errors in KiCad
  (seed 5, `--via-cost 60`, the best of six). Third-party boards without the 17 slowest, seed 0: dev −11 %, holdout −14 % vias,
  none worse. The 17 slowest were not run with this version; some will take longer than the 120 s limit of `corpus.py`.
  Time: about 3× on those boards (z80 3 → 13 s, m68k 11 → 58 s, handheld 6 → 32 s). Learned: more passes of one kind do nothing,
  different kinds do; most /GND vias on the handheld are stitches for islands, not routing. Next: speed. Ideas: do not try a move
  again where nothing has changed since, smaller search windows for moves, `the_larger_clearance_of_two_nets_is_kept` takes over 60 s.
- 2026-12-17 — Speed, first step. Searches with many targets (a net's own tracks) bound the distance by tight boxes around groups of
  targets instead of one box around all of them, so they visit fewer cells. Output is byte-identical on the handheld, z80, m68k and 18 dev
  boards: m68k 58 → 45 s, handheld 34 → 28 s, z80 unchanged (13 s), the dev boards 274 → 226 s in all.
  Tried and left out, because it costs vias: moves in an ordered queue without waiting for the end of each batch of 8 (handheld
  22 s, m68k 39 s, z80 10 s, but 5–8 % more vias; a move tried against an older state fails more often; one move at a time gives
  the old quality, so it is not a bug). Search windows around a move: 20–80 cells, up to twice as fast, 5–14 % more vias. Skipping moves
  with no change within 8 cells since the last pass: about 5 %, only measured together with the queue. m68k varies by ±8 vias
  between seeds with the queue and ±3 without: compare several seeds.
- 2026-12-18 — Speed, exact tries that did not pay (results byte-identical, time not better, so left out): trying the next groups
  of moves ahead while one group is decided on, and throwing that work away (stopping its searches) when the group changes
  something: m68k 45 s with none ahead, 50–58 s with one or two groups ahead, as most groups change something. Remembering
  each cell's A* bound in a grid-sized array: m68k 47 → 51 s, the memory costs more than computing it again. Learned: in the
  clean-up the threads mostly wait for the slowest move of a group of 8; that wait is part of the result (a move sees the
  commits of earlier groups), so more speed there changes the routing, and so far that has cost vias.
- 2026-12-18 — The 17 slowest third-party boards, not run since the new moves: none worse in open connections, vias fewer on most
  (Issue420 405 → 220, Issue190 unchanged), one that timed out before finishes now, two (dev) still take over 285 s. Time up to 10×
  (Issue113 12 → 112 s, Issue420 26 → 254 s).
  Found on Issue732-CM5: when the clean-up cut a pad off from a plane, *all* pushing moves were thrown away. Now every change of the
  clean-up is checked against the planes when it is committed, and only that change is dropped (ADR-0013, update).
  CM5 218 → 186 vias, RoyalBlue54L 9 → 7 open. KiCad, four 4-layer boards with inner pours: 6502 118 → 100, m68k 171 → 146, m68k-030
  350 → 302, m68k-030-cpld 383 → 343 vias, starved 5 → 2, open 0. 18 third-party boards with planes, 2 seeds: dev 180 → 173, holdout
  1402 → 1396 vias, open and errors the same. z80 (no planes) is byte-identical. KiCad caught a first version that
  passed our own checks: it cut the planes of m68k-030 up with tracks (60 vias, 7 starved).
- 2026-12-18 — Copper text and graphics (board text, antennas, solder jumpers) are not in the DSN that KiCad exports, so tracks crossed
  them. `scripts/kicad_check.py` now adds them as keep-outs; around a pad that is part of a shape there is room for a track. KiCad:
  6502 (short) and m68k (clearance) have no errors left, same number of vias; watchy 8 → 3 errors, 6 → 7 open (tracks went through the
  antenna before). What is left there and on tigard are tracks to the shape's own pads: the shape has no net for KiCad.
  Known gap: a DSN exported by hand from KiCad still lacks them, and the router cannot know.
- 2026-12-18 — Fewer stitches (ADR-0016). The last step put a via on a closed island before it tried a short track on another
  layer. Now the via comes after it. KiCad, 18 boards, seeds 0–2, the same routes before this step: 2773 → 2524 vias, starved
  23 → 22, 0 open, no other errors. handheld 191 / 182 / 177 → 174 / 164 / 165 vias (one starved pad more with seed 2). Third-party
  boards with planes, seed 0, without the 9 slowest: dev 759 → 756, holdout 913 → 911 vias, all else the same. z80 and m68k in
  `examples/` (no pours) byte-identical. Not run: the 9 slowest. Learned: compare post-passes on saved routes, that takes 3 minutes
  for 36 routings with KiCad. Next: the signal vias of the handheld.
- 2026-12-18 — Fewer signal vias (ADR-0013, update): the slack of the pushing moves falls slowly, as in annealing, and a via counts more
  where moves are compared. KiCad, 18 boards, seeds 0 and 1: 1681 → 1556 vias, starved 13 → 12, 0 open; the 10 of them not tuned on
  −7 %. handheld 153 and 149 vias (Freerouting 156), with 1 and 3 starved pads in KiCad (before: 1 and 0). z80, 6 seeds: mean 129 → 120
  vias (seed 0 alone 127 → 129), m68k, 3 seeds: 103 → 94. 168 third-party boards: dev −3 %, holdout −1 %, none worse in open connections.
  The price: length about +1 %, time z80 13 → 20 s, handheld 27 → 38 s, m68k 46 → 60 s. Not run: the slower third-party boards.
  Learned: one setting at a time drowns in the noise (±3 % over 16 runs); follow a trend over several. Next: time of the clean-up.
- 2026-12-18 — Time of the clean-up. 83 % of it are the A* searches, and half of those was the distance to the boxes of targets. That is
  computed with SIMD for all boxes at once now: z80 21 → 18 s, handheld 39 → 32 s, m68k 59 → 54 s, byte-identical on these, on
  18 KiCad boards and on 3 of them with `--diagonal`. Tried and left out (dev boards, 2 seeds, 1031 vias and 782 s of processor time before):
  stopping the repair searches of a move at 500 cells above the lower bound: 489 s, but 1186 vias; at 800: 1044 vias, no
  faster. So the long detours, 15–20 % of the searches and over half of the work, are where the gain comes from. Stopping at what the move can
  still gain: hardly ever reached. Surroundings of vias in groups of 24 instead of 8: 4–16 % less time, 1062 vias; at most 10 or 16
  instead of 60 searches for them: 7 % less or no less time, 1066 and 1045 vias. Keeping g in the heap, to compute the bound once per cell: no
  fewer cycles. Learned: the number of searches says little, count the cells; and compare cycles (`/usr/bin/time -l`), as wall
  time varied by 60 % with other work on the machine. Next: 4 of 10 cores are busy in the clean-up.
- 2026-12-18 — Idle cores in the clean-up, nothing changed. 3.9 of 10 cores are busy, as a group of 8 moves waits for the slowest. Groups of 16:
  z80 17.5 → 13.5 s, handheld 31 → 27 s, m68k no faster. The dev boards did not show the price (4 seeds: 2068 vias both), others did:
  KiCad, 18 boards, 2 seeds: 1556 → 1568 vias, starved 12 → 15; third-party boards dev 2258 → 2295, holdout 1098 → 1115 vias. Left
  out, as quality comes first. Groups of 32: 2128 vias on the dev boards. Moves of like cost in one group, guessed from the pass
  before: 13.9 → 13.6 s in a simulation on recorded moves of z80, not built; with perfect foresight it would be 7.6 s. The held-out KiCad boards
  were not run over 4 seeds to the end.
- 2026-12-18 — Progress and early stop (ADR-0019): the router calls a watch between batches and can be told to end with what it has.
  CLI `--time-limit`, `routeJson` with a progress callback, attempts and a time limit, TypeScript types. z80 with 3 s: complete and clean,
  177 vias instead of 129. Half-done: the desktop app does not show the progress or cancel yet.
- 2026-12-18 — Desktop: progress and a Stop button, over a Tauri channel, at most ten updates a second. Every route starts from the board as
  it was opened, as tracks on the board are kept: a second route after a stop would have been stuck with the half-done copper.
  Driven by a script in the real window on z80: stopped after 4 s it is complete with 175 vias, 0.2 s after the click.
- 2026-12-19 — The open items of "Specctra in / out". Pads on the back were right all along; a board made with KiCad's own Python
  proves it now. Sessions for EasyEDA are in its unit and with its via names, but nobody has imported one there yet. Boards that
  do not converge are negotiated again from where they ended, with cheap conflicts (ADR-0012, update): FHT-8086 71 and 77 → 57
  open, 150 random crowded boards 104 → 51, third-party boards hardly (most of their open connections are in the files).
  Seen on m68k-030-cpu with planes: after 7 minutes on two threads (stopped in pass 19–22) the pushing passes had removed 5–11 of about
  700 vias, nearly all in the first eight; moves without a gain keep it going. Next: end the clean-up when a round of passes removes
  nothing; pads cut off from planes.
- 2026-12-19 — The clean-up goes on to its last round when a round gains no via (ADR-0013, update). Same vias on 17 dev and 16 holdout
  boards, 4–8 % less time on the dev boards; m68k-030-cpu with planes needs 14–23 passes instead of up to 30. z80 and m68k unchanged: they
  gain in every round. m68k-030-cpu with planes is still slow (6–8 minutes on two threads, four runs at once): the first two rounds
  take most of it, probably as every change is checked against the planes; not profiled. (It is not that check, see below.)
- 2026-12-19 — Profiled m68k-030-cpu with planes: the check against the planes is about 2 % of the work, the A* searches are nearly all the rest. The distance
  bound now counts all layer changes and knows closed layers, and vias pass closed layers without the heap (ADR-0015, update):
  156 → 111 s, same copper there and on 34 boards. Learned: profile before naming a cause in this log.
  Next: long joins in the clean-up (a few nets with searches of 0.5–1.8 M cells) and idle threads.
- 2026-12-19 — Planes on m68k-030-cpu checked again in KiCad after the later changes (negotiating again, clean-up, distance bound): 8 seeds
  (0–3 with via cost 30/60, 4–7 default), all 499 connections made, 0 errors, 0 warnings, 87–108 vias, 150–190 s with four runs at
  once. The old "2 of 16 seeds leave a pad cut off" no longer shows; only 8 of the 16 seeds were run, so a rare failure is not excluded.
- 2026-12-19 — Issue289 FHT-8086 re-run (seed 0, 372 s): still 57 of 637 open, 26 nets failed, 396 vias, DRC clean. Marked as a limit of
  the board's capacity (ADR-0018) rather than tuned further: a run takes 6 minutes and a fix for one board would be fitting.
- 2026-12-19 — A session imported into EasyEDA Pro for the first time (File → Import → Auto Router (SES); the entry is grey unless the PCB editor
  is the active tab). rosco_m68k exported from EasyEDA Pro: Sigil closed the 2 open nets (5 unconnected → 0, 0 vias, 0.75 s), the import gave no
  error and the tracks showed up on the board, by the user's look: not measured. Our DRC shows the same 41 violations (20 shorts) with and
  without the session: they are in the board's own wiring, not new. Not done: EasyEDA's DRC after the import; a board with vias to see their
  names and size there.
- 2026-12-19 — Measurement: `sigil bench` reports where the route time went, from the progress reports (ADR-0019: the clock stays out of the
  router), and `cargo bench -p sigil-router` has micro-benches of the CPU solver. z80 (17.6 s): pushing 15.9 s, negotiation 1.2 s, clean-up 0.3 s,
  start 0.09 s, finish 0.04 s, so the time of one attempt (open item above) is almost all in the pushing passes. Result byte-identical to
  before. Solver on 300×200×4 cells: full field 10.7 ms (bend cost 20.8), A* 5.2 ms (22.4), window 5.4 ms (18.3). Learned: the bend cost
  is 2–4× the time; "start" cannot split the grid build from the first batch without a clock inside the router.
- 2026-12-19 — DRC: a track that ends in the middle of another of its net is checked for the acute angle, too (warning, ADR-0007 update). z80,
  m68k and Freerouting's z80: still 0 warnings; rosco_m68k's own EasyEDA wiring: 18 → 26. Typed clearances (`smd_smd`, on 150 of 195 corpus
  boards) are pad-to-pad, so not checked; the ones that matter to routing are on 3 boards, and `board_outline` / `hole_to_hole` on one
  (Altium). Pad-hole spacing waits for the KiCad importer. Learned: look at how often a thing occurs in the corpus before building it.
- 2026-12-19 — Desktop viewer: layer toggles (copper layers with All/None, plus pads, vias and planes), cursor-centred wheel zoom,
  drag pan, fit/zoom controls and keyboard shortcuts (`F`/`0`, `+`/`-`), plus real pad shapes (circles and rounded rectangles),
  board boundary polygons and translucent plane fills. Verified interactively in a browser on a routed `demo-4layer.json`
  (toggles, wheel/button zoom, drag pan, fit, zero console errors) and built with `cargo build -p sigil-desktop`.
- 2026-12-19 — Parallel restarts and per-attempt threads without oversubscribing cores (`sigil-cli::plan_concurrency`):
  defaults split `cores` across parallel `--attempts` (`jobs = min(cores, attempts)`, `threads = max(1, cores / jobs)`),
  setting only `--jobs` gives each job `cores / jobs` threads, and setting only `--threads` caps `jobs` to `cores / threads`;
  `Threads::run` also executes one task on the calling thread instead of spawning an extra OS thread.
  `z80.dsn -a 2` on 10 cores: **74.9 s → 34.3 s** (2.2× faster), identical copper (attempt 0: 129 vias / 9 638.7 mm;
  attempt 1: 126 vias / 9 534.3 mm, DRC 0/0/0/0).
- 2026-12-19 — Restarts in the desktop app (`sigil-desktop`): `route_board` accepts `attempts` (1/2/4/8 in the UI),
  runs `optimize::variants` in parallel on the CPU (splitting cores across attempts and per-attempt threads without
  oversubscribing) or sequentially on the GPU, reports completed/total attempts with shared rate-limiting, respects
  Stop between attempts, and keeps the best result via `optimize::best`. Covered by unit tests in `sigil-desktop`.
- 2026-12-19 — DFM warnings in the DRC (`ViaInPad` and `PadEntry`, ADR-0007 update; also added to `sigil drc`
  output and `sigil-wasm` TypeScript types). `ViaInPad` flags via drills overlapping small SMD pads of the same
  net (narrow side < 2.5 × via diameter); `PadEntry` flags tracks entering a pad so off-centre that the track
  overhangs the pad's silhouette (`offset + width / 2 > half_perp`). On z80: Freerouting's SES has 1 `PadEntry` /
  0 `ViaInPad`, Sigil (`--push-passes 0`) has 14 `PadEntry` / 0 `ViaInPad`. Teardrops wait for native `.kicad_pcb`
  (not representable in Specctra SES).
- 2026-12-19 — Native KiCad `.kicad_pcb` importer (`sigil_io::kicad`, Phase 2): reads copper layers (including
  `*.Cu` / `F&B.Cu` / `In*.Cu` wildcards), KiCad 6–9 `(net id "name")` tables and KiCad 10 inline `(net "name")`
  references without a top-level net table, legacy `(net_class …)` rules, `Edge.Cuts` outline and interior cutouts
  (`gr_*` and footprint `fp_*` lines/arcs/rects/polygons/circles), footprints → pads (with KiCad Y-down rotation,
  `circle`/`rect`/`oval`/`roundrect`, and `np_thru_hole` cutouts), pre-routed `segment`s, `arc`s and `via`s
  (net-less copper kept as obstacles), copper pour `zone`s (`Plane` + `plane_clearance` / `thermal_gap`), and
  keep-out / `copperpour not_allowed` rule areas (punching subtracted windows in `Plane::holes`); also added
  `\"` / `\\` string escaping to `sexpr` and wired `.kicad_pcb` into the desktop app. Verified against real KiCad 10
  output (`back-side.kicad_pcb` vs `back-side.pads.txt`: all 48 front/back rotated pads and 4 inline nets match).
- 2026-12-19 — Pad drills (`Pad::drill`, from `.kicad_pcb`): the DRC checks via drills against pad holes (`HoleSpacing`) and the
  router keeps exactly `hole_to_hole` from them; without a drill (DSN) all is as before. `PadEntry` is now an exact test
  on the pad's copper in place of the projected silhouette, which missed oblique entries near corners (ADR-0007, update).
  z80, m68k and two unrouted `.kicad_pcb` boards route the same as before, 0 violations / 0 open / 0 errors; only the number of
  `PadEntry` warnings changes (z80 16 → 32, m68k 42 → 73). Not done: the router does not avoid them yet; drill offsets.
- 2026-12-19 — Fewer `PadEntry` warnings in `smooth` (`sigil-core` + `sigil-router`): `ClearanceIndex::pad_entry_ok`
  exposes the exact DRC check (and `own_pads_touched` now requires a strong touch so shortcuts never degrade a pad join
  to a graze). In `smooth.rs`, degree-2 vertices inside pads are no longer fixed (so bends right at a pad rim are
  smoothed away instead of leaving an overhanging segment), shortcuts and chamfers guard against introducing `PadEntry`
  warnings (and take equal-length octilinear alternatives that reduce them), remaining 135° rim bends slide inward or
  outward off the rim, and `merge_in_pads` deduplicates identical stubs and merges collinear segments across points inside
  pads. Results (0 violations, 0 unconnected, 0 errors, 0 `AcuteAngle`): z80 **32 → 0 `PadEntry`** (129 vias, 9 639 →
  9 599 mm, 8 splits, 17.3 s); m68k **73 → 5 `PadEntry`** (91 vias, 27 037 → 26 994 mm, 6 splits, 55.1 s).
- 2026-12-19 — Native KiCad `.kicad_pcb` exporter (`sigil_io::kicad::write_pcb`, Phase 2): writes newly routed
  `segment` and `via` nodes right before the closing `)` of the original `.kicad_pcb`, preserving footprints, zones,
  rules, graphics, and pre-existing copper untouched; matches KiCad 6–9 numeric `(net <id>)` or KiCad 10 inline
  `(net "<name>")` encoding with exact integer-nm mm formatting and deterministic UUIDs. Wired into `sigil route`
  (default `<input>.routed.kicad_pcb` for `.kicad_pcb` inputs). Verified with round-trip unit tests and end-to-end
  against KiCad 10.0.8 `kicad-cli pcb drc --refill-zones` on `solderdemon_6502-handheld.kicad_pcb` (116/116 nets,
  0 unconnected, 0 clearance/edge/keepout/hole errors, 0 warnings in 3.0 s with `--push-passes 0 --edge-clearance-mm 0.5`).
- 2026-12-19 — Section 3 ("Model correctness for real boards") sweep:
  - `.kicad_pro` rules (`sigil_io::kicad::apply_kicad_pro`, `DesignRules::min_track_width`): reads `min_track_width`,
    `min_copper_edge_clearance`, `min_hole_clearance`, and `min_via_annular_width` from companion `.kicad_pro` files
    in `sigil-cli`, and uses `min_track_width` as the default escape neck-down floor when `--neck-width-mm` is not set.
  - Multiple board outlines (`Board::extra_boundaries`, `Board::boundaries`, `Board::contains_point`): `specctra::dsn_from_str`
    reads all `(boundary …)` polygons for panels (Issue034); DRC, planes, routing grid, alignment, and desktop viewer all
    honour every outline.
  - 45° steps on the GPU (`wavefront.wgsl` + `sweep.wgsl`): added 8-neighbour no-corner-cutting relaxation with `diag_extra`
    to `wavefront.wgsl` and two dirty-tracked diagonal min-plus scan passes (`relax_diag1`, `relax_diag2`) to `sweep.wgsl`
    while keeping 8 storage buffers; parity-tested cell-for-cell against `CpuSolver` / `WindowProblem::solve_sweep` on Metal.
  - Verified already-done items (`sigil drc` plane/thermal flags via `RuleArgs`, all-layer through-via footprints during
    search, and `smd_smd` intentionally excluded per ADR-0007). Tried widening off-grid escape footprints with `track_keepout`
    to close the ≤ 16 µm midpoint gap, but it broke `pins_without_room_to_spare_are_reached` and was reverted.
  - z80 baseline unchanged (129 vias, 9 599.4 mm, 0/0/0/0 DRC, score 0.853, 17.2 s).
- 2026-12-20 — GPU fast path (`sigil-gpu` + `sigil-router`, Apple M5 Metal, ≤ 8 storage buffers per shader stage):
  - Goal-directed bounded sweeps (`WindowBound` in `sigil-router::window` + `sweep.wgsl`): pass-synchronised `best_cur`/`best_next`,
    workgroup-cached target boxes and layer `Detour` ways, exact Manhattan/octile row & column interval trimming `[lo, hi]`,
    barrier-free `walk_line_serial` for short/trimmed lines (`len <= 48`), compact sorted target lists in `sources`, and per-round
    convergence freeze (`start_block` / `next_round`), cell-for-cell identical to `WindowProblem::solve_sweep`.
  - GPU base-grid + sparse `CellDelta` materialisation (`prep.wgsl`), persistent VRAM slot arena with incremental full-board slot
    patching, and fused GPU target selection + backtrace (`trace.wgsl` via `WavefrontSolver::solve_grid_paths`), eliminating full
    distance-field readbacks and per-expansion CPU grid uploads.
  - Lockstep batching extended to fixed-copper via clean-up (`cleanup_fixed`, `CLEANUP_GROUP = 8`) and pushing moves (`push_lockstep`
    with concurrent isolated `Lane`s in `shove::push_all`), keeping byte-identical routes to CPU.
  - Benchmarks on `z80.dsn` (Apple M5 Metal): `--push-passes 0` **38.1 s → 16.2 s** (`2.35×` faster; rounds `120 416 → 26 632`,
    submits `8 654 → 2 801`, materialised cells `2.71 B → 592 M`; 220 vias, 9 540.7 mm, DRC 0/0/0/0); window preset (`--window-margin 20
    --connection-window --window-max-margin 100 --batch 32 --push-passes 0`) **18.3 s → 8.7 s** (`2.10×` faster, sub-10 s); full
    30-pass default (`--strict`): **129 vias, 9 599.4 mm, DRC 0/0/0/0, score 0.853** (exact parity with CPU, 151.9 s).
    Tried and reverted: unpruned Voronoi continuation across multi-pin tree growth (inflated rounds/submits without target pruning).
- 2026-12-21 — Track–track footprints exact next to escapes (`geometry::edge_cells`). Grid steps run between lattice points,
  so centre tests were already exact between grid tracks; the gap was a grid step cutting past an off-grid escape between two
  centres that are both far enough. The escape's footprint now also holds the nearer end of every such step — only cells in a
  thin band (median formula, `√(d² + (step/2)²)`), and only where a step really comes too close; banning the whole band (tried
  2026-12-19) closed pin gaps that are wide enough. A randomised test checks every step around 600 escapes, with and without 45°.
  z80 byte-identical (129 vias, 9 599.4 mm, DRC 0/0); corpus, seed 0, 30 s limit: all 174 boards both finished identical.
- 2026-12-21 — Issue103 "regression" (corpus timeouts since `j1`): not a bug, the price of renegotiation (427e95b) and pushing.
  Seed 0, CPU, 435 s, 1 open, 1416 vias, DRC 0/0. First negotiation 89 s → 30 open; renegotiation round 0, 95 s → 1 open;
  round 1, 59 s → 3 open, thrown away; pushing 188 s for 64 vias (4.5 %): 52 of them in the first 11 of 29 passes (78 s),
  passes 20–28 gain 1. Levers, not tried yet: a time budget for the push passes relative to their gains, and for renegotiation
  rounds that start from very few open connections. Both are trade-offs to check over the corpus, not fixes.
- 2026-12-22 — First comparison with Freerouting 2.4.1 on boards other than our own: `scripts/compare_freerouting.py`, 23 corpus boards
  picked by size only (one per family, no copper of their own, 40–1000 pins, every second one), 120 s and two cores for each router,
  one seed. 21 have a result of both (Freerouting left no session on 2). Open + faults: Sigil better on 14, worse on 3, equal on 4 (dev 10 / 2 / 4,
  holdout 4 / 1 / 0). Complete without faults: Sigil 17, Freerouting 5. The sums of open connections (43 / 1152) are mostly one board
  that Freerouting did not get through (FHT-VGA, 721). Only 4 boards are complete with both: 94 / 206 vias, but Sigil's tracks are longer
  (median +12 %, worst +30 %). Time limit not the reason: with 290 s and no limit of passes four boards that Freerouting had left
  open stayed open (10 → 5, 8 → 5, 7 → 7, 15 → 15 by its own log). Worse for Sigil on dev: Exit-stub-turned-qfn (20 of 20 nets open, Freerouting 4; a QFN at
  45°, see the open item on pad shapes) and DAC2020 bm11 (7 / 2 open; cause not known, its pads are exact).
  Learned: our DRC is no fair judge of others on such pads: 67 of its faults against Freerouting on two boards were false, so the script
  checks faults at pads again with the real outlines (`scripts/exact_pads.py`). Not done: KiCad as the judge, Freerouting 2.6.0, the other
  half of the boards (`--offset 1`), several seeds.
- 2026-12-22 — Exact pad outlines (ADR-0020), found by the comparison above. Pads off their pin, turned by odd angles or irregular were a
  rectangle around the pin; now they are `PadShape::Polygon`, from DSN and `.kicad_pcb`. A second fault came up in the test: a pad narrower
  than the pitch could lie beside the centre of its cell, so that the track ended next to the copper; such pads get an escape now.
  Corpus, seed 0, `--push-passes 0`, 20 s limit, old → new: dev open 194 → 173, violations 381 → 295, holdout 581 → 579, 428 → 319 (those are
  mostly false faults at copper that came with the files); 17 boards better, 0 worse, vias +0.1 %. Exit-stub-turned-qfn 20 → 2 open (Freerouting
  4), Issue110-RelayModule 30 → 7 (and 1 → 32 s, as it negotiates now instead of giving up). z80 and m68k unchanged (129 vias / 9 599.4 mm, 91 /
  26 993.9 mm). `exact_pads.py` finds no fault in the new routes of five boards. bm11 (7 open) is not explained by this.
- 2026-12-22 — Track length, where Sigil was behind Freerouting (median +12 %). Where it comes from, on 15 dev boards: the clean-up buys vias
  with length. Without clean-up 1775 vias / 61.2 m, by default 1140 / 64.9 m, with `--cleanup-via-cost 60` 1355 / 61.8 m, ~15 mm per via.
  New post-pass `slide` gets part of it back at no price: vias and T-junctions, which `smooth` leaves in place, move to where their
  45° arms are shorter. Same routes otherwise. 9 dev boards −2.5 % (up to −6 %); corpus with `--push-passes 0`, 6 s limit, 166 boards: dev −1.3 %,
  holdout −1.2 %, vias the same, no board with more open connections, violations or errors; bends +0.3 % / +2.1 %. z80 9 599 → 9 450 mm, m68k
  26 994 → 26 842 mm. Did not help: six length passes after pushing instead of one (−0.1 %); `--diagonal` (−5 % length, but +26 % vias and 9 more open
  connections). Open: the price of a via (`cleanup_via_cost` 200) is in cells, so it is worth more mm on a coarse grid; 100 gives +26 % vias for
  −6.6 % length on 9 dev boards, but on z80 (one seed) 130 vias and 9 196 mm.
- 2026-12-22 — `cleanup_via_cost` 200 → 100 by default (the user's choice, ADR-0013, update): length −1.9 % (dev) and −2.5 % (holdout) for
  +11 % / +6 % vias, no board with more faults. z80, 3 seeds: 138 vias, 9 169 mm, both better than Freerouting (194, 9 220). m68k pays most: 90 → 153
  vias for −2.8 %, and the handheld has more than Freerouting again (153 → 195, Freerouting 156). Idea: price a via in mm, not in cells, so that it means the same on every grid.
- 2026-12-22 — Roles of nets, a prototype, off by default (ADR-0021). `--intent auto` guesses from the names what a net is for, `--intent FILE` takes
  it from a person or a language model. New post-pass `widen`: resistance of ground −38 % / −53 % (dev / holdout), of power −26 % / −48 %, at the same
  vias and length, no board with more faults. Tried and dropped: clocks, pairs and fast nets first (own via price, weight, order): on holdout no
  fewer vias and longer tracks. Learned: other nets are not what makes the important ones long, so priorities do not help them.
- 2026-12-22 — Differential pairs (ADR-0022), with `--intent` only. New pre-pass `pairs` lays both nets as one centre line on the empty board, vias
  side by side; the router goes around them. Coupled length 10 → 63 % on 10 dev boards, 74 → 84 % on holdout, difference in length
  158 → 100 and 130 → 67 mm; no holdout board worse. CM5 (18 pairs) is not
  complete with them even without a time limit (5 open; 0 without pairs). KiCad: usb-to-uart and tigard 0 open, 0 errors, 0 warnings.
  Learned: most failures were ends walled in by pads after a few steps, so probe both ends before a long search; copper without a pad is ignored by the
  router, so free ends need a pad while routing; a pair that turns right at its vias cuts into the other's via. Half-done: BGA (PocketBone 11 %),
  length matching, a pair in the way is dropped, not moved.
- 2026-12-22 — Pairs move out of the way (ADR-0022). Drafts (negotiation only) find what stays open; it is routed as if there were no pairs, and only
  those pairs that it cannot do without are laid again around it. No board that finishes in time is worse; coupled 4 → 40 % (9 dev boards) and
  74 → 84 % (holdout), Issue297 keeps its pair. CM5: 5 → 1 open in the draft, as many as without pairs, but the full
  route closes the last one only without pairs, so without a time limit it still drops them. Learned: the direct way hits ten pairs of a bus where three have to move, so put the others back one at a time; a draft must
  not save the zones, or it spends its time on that. Also: benches on a laptop with a closed lid get it too hot, macOS then sleeps in the middle.
- 2026-12-24 — Clean-up faster, same routes. It spends most of its time pushing (CM5 90 %), so where does that go? Per second the moves of whole
  nets gain 5 to 10 times as much as those around a via, and rounds 3 and 4 give 36 vias for 29 s where the first two give 537 for 87 s (27 dev
  boards). Still no other schedule was better (21 dev boards, 2 seeds): without the moves around vias +14 % vias, half of them +1.6 %, and ending rounds
  that gain under 2 % +0.6 % vias for −6 % time. Remembering failed moves never skipped one: moves with slack change something everywhere.
  Groups of 16 moves instead of 8: +0.8 % vias (4 seeds), faster only with many threads. What stayed gives identical results: the bans of a rule class
  stay in force between two searches (`Congestion::keep_bans`), track and via costs are computed apart, the queue of the A* carries g.
  9 dev boards with 8 threads −10 % (one −19 %), 51 holdout boards −9 % with identical results, CM5 158 → 149 s, z80 10.2 → 9.4 s. Next lever:
  with 8 threads 28 % of the time is waiting for the slowest move of a group.
- 2026-12-24 — Second comparison with Freerouting 2.4.1 (`scripts/compare_freerouting.py`, both halves, 45 boards, 60 s and two cores each, one
  seed, `--intent` off): 43 have a result of both. Open connections, for Freerouting the lower of its own log and our count: Sigil better on 32, worse
  on 3, equal on 8 (dev 23 / 1 / 5, holdout 9 / 2 / 3); everything connected on 32 against 7. On the 26 boards where nobody hit the limit: 15 / 3 / 8, 20
  against 7. Only 6 boards are complete and without faults with both: 121 / 215 vias; length on four of them median +1 % (+12 % before), on the
  other two up to +26 %. Too few for a verdict on length.
  Our count agrees with Freerouting's log on 31 of 43; on CM5 it is unfair (108 against 29 in the log), so do not quote the sums of the script.
  Lost on dev: bm11 (7 / 2 open). The automatic pitch of 0.2 mm is too coarse for its small pins: 4 open with 0.1 mm. The garland with the turned QFN went
  from 2 to 0 with a quarter of the pitch (by chance, see below); Pajalnaja (1) and Mini Auto Pilot (151) do not change. Next: a finer grid by itself where pins cannot
  be reached in the first iteration. Not done: KiCad as the judge, Freerouting 2.6.0, several seeds, more than 60 s.
- 2026-12-24 — A finer grid by itself where the usual one does not reach the pins (ADR-0023, `engine::pitch`). On 3 of 75 dev and 6 of 61 holdout boards,
  8 of the 9 with fewer open connections (bm11 7 → 4, holdout 62 → 45), none with more; all other boards that finish are unchanged. Learned: a separate
  probe before the route cost 14 % time on boards that do not need it, while the first iteration knows the answer already. Tried and
  dropped: the same where pins are reached but the room is short (0 of 75 dev boards better; the turned QFN that is complete with 0.0467 mm is not
  with 0.04675 mm: look at the neighbours of a lucky number before building on it).
- 2026-12-25 — Finish line of 0.1 (ADR-0024). Rules that a DSN leaves out come from the `.kicad_pcb`; narrower tracks where room is missing; holes keep their own
  clearance, not that of the board edge. Exam on eight unseen boards against Freerouting 2.6.0 (120 s, KiCad judges): first run 3 against 1 complete, after one round
  of fixes still 3, with 172 instead of 174 open connections (501 there). On the eight popular boards used for development: 8 complete against 0. Corpus without a
  KiCad board: the 172 boards that finish within 20 s route as before the hole fix; boards cut by the limit vary (unconnected 800 → 820 dev, 883 → 893 holdout).
  Left as known limits: dense boards (Glasgow 56, ULX3S 111 open), copper drawn in footprints without a net is not seen, `escape::detours` takes up to 10 s per
  grid on big coarse boards without KiCad rules (was 28 s), and the limit is overrun by up to 20 s when a second route follows (Corne).
- 2026-12-25 — Release 0.1.0. A tag `v*` builds the command line for macOS, Windows and Linux into a draft release. First tests on Windows: everything but
  the GPU passes. `gpu_grid_paths_with_deltas_and_slot_reuse_equal_cpu` ends there with an access violation, with one test thread as well; the other
  parity tests pass. Whether that is the software adapter of the runner or our use of DX12 is open: it takes a Windows machine with a GPU.
  Until then the Windows binary is built without the GPU.
- 2026-12-27 — KiCad plugin (ADR-0025): it routes a copy of the `.kicad_pcb`, so the importer now carries all the weight. Sixteen boards that way against KiCad:
  11 complete, 8 of them without an error (DSN with `--kicad-board`: 11 and 7), no more shorts through drawn copper; worse on the two dense ones (Glasgow 56 → 65,
  ULX3S 111 → 174 open, not looked into; one run each, cut by the limit). The importer read Glasgow and Corne so wrongly that nothing was routed: windows in rule areas; curves
  and panels on the edge. Learned: our own benchmark prepared the DSN better than a user would; measure what the user runs. Distances to long outlines are found by
  blocks of cells now: same results on 56 corpus boards, z80 and m68k. Tried by hand in KiCad 10 on macOS: install from file, route, undo. Not tried: Windows, Linux,
  KiCad 8 and 9, the "Stop and keep" button with the mouse (its way through `--remote` is), the plugin job of the release workflow.
- 2026-12-27 — Why the dense boards got worse with 0.2.0 (ADR-0012, addition): not the new way to read boards, which gives nearly the same board as a DSN, but a negotiation
  that wavers until the time is up, by chance in one run and not in the other. It ends now when many conflicts hardly become fewer. KiCad, 120 s: ULX3S 174 → 97 open,
  Glasgow 65 → 43; LibreSolar 1, Watchy 2, Corne 0, HackRF 0 as before or better. Learned: a comparison of two single runs of a dense board says nothing, look at the log first. Still far from
  complete.
- 2026-12-27 — Version 0.2.1, and the repository made ready to be public: nothing secret or personal in any object of the history, licences of all linked crates in the downloads
  (`scripts/third_party_licenses.py`), licence and origin of the reference boards, a template for problems. All sixteen boards of the README again: 11 complete as before.
  TODO: pico-ice, seed 0, has 253 vias instead of 152. The first route keeps the zones' layers free of tracks, the second one ("again with the zones' layers for tracks") is made
  only if the first is incomplete, and it was better in all three seeds. When a first route needed much salvage, make both and compare errors and vias, not only open connections.
- 2026-12-28 — Faster GPU sweeps (`sigil-gpu`, Apple M5 Metal, results still equal to the CPU): one dirty bit per (x, y) stack instead of a word, prefix scans over 32 lanes with fewer
  barriers, `sync_best` and `next_round` merged into `end_round`, no via pass on boards with one layer, a short way for searches with one target box, and a cap on `f` from the start
  (`Meta.cap`): a search that finds nothing below the cap runs once more without it, on the costs already in VRAM (`gpu_f_cap_matches_cpu_exact`).
  `z80.dsn --push-passes 0`, two runs each: GPU **15.3–16.0 → 10.9–11.3 s**, copper byte-identical to the CPU (222 vias, 9 170 mm, DRC clean); window preset 8.5 → 6.9 s. The CPU needs
  1.7 s (3.0 s with one thread), on m68k 6.9 s against 40.6 s, so `auto` stays on the CPU.
  Tried and dropped, all exact: several attempts in lockstep on one GPU (`z80 -a 8` 124 → 92 s, but the CPU needs 12.6 s, slots in VRAM were not reused, and with a time limit no attempt
  finished: `-a 4 --time-limit 25` gave 92/95 nets instead of 95/95); windows chosen by the solver (15.9 → 21.3 s); columns relaxed serially (27.4 s); rows scanned in merged tiles
  (18.2 s); dispatches trimmed to the cap's box (11.0 → 11.5 s).
  Learned: z80 gives about two searches per GPU batch, far too few to fill the GPU, and a sweep touches many more cells than A*. More tuning of this kernel will not close a gap of 6×; that
  would take another algorithm (a frontier of active tiles, Δ-stepping), with no certain gain.
- 2026-12-28 — pico-ice (the TODO of 2026-12-27; ADR-0017, addition): a complete first route with faults that has 10 % or more of its tracks in the zones is compared with one that may
  use them freely. Seed 0, KiCad: 253 → **152 vias, 5 → 0 errors**, 69 → 80 s; seeds 1 and 2 took the second route before, too, as the first was incomplete. The sign is the share of
  track in the zones (pico-ice 30 %, other complete first routes 0–4 %, but 51 % of the few new tracks of the coldfire DSN), not the salvage as the TODO had it. Of 14 boards with such zones only pico-ice changes (six of
  them ran into the limit of 200–300 s, where there is no second route), so this is a safety net, not a general gain; coldfire showed that a route without faults has to stay. Still open: why repairing one plane after the clean-up sets off
  conflicts among 80 nets on pico-ice, 20 s for nothing.
- 2026-12-28 — Routing a selection (ADR-0026, `engine::select`, `--net`, `--pads`, the plugin). The router gets a board with the pieces of the nets as nets of their own, so it needed no
  exceptions. Learned: only a run through KiCad showed that a pad on a plane must not stand for the whole plane (43 connections for one capacitor), and that inner planes need the net of
  their own piece (36 tracks for one connection). Then tried in KiCad's PCB editor (10, macOS): choice, route, stop by Cancel, one
  Undo and Redo for all of it. That found what scripts had not: "all 57 connections are routed" with four of them cut out of pours by the same tracks. These are routed again now, and KiCad
  counts what is cut elsewhere. Not done: Windows, Linux, KiCad 8 and 9; what is routed first stands in the way of the rest (pico-ice 0 → 30 open), as existing copper never moves.
