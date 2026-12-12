# Architecture

## Data flow

```
 file (JSON / KiCad / DSN)
        │  sigil-io
        ▼
   Board  (sigil-core: pads, nets, layers, rules — integer nm)
        │  RoutingGrid::from_board
        ▼
 RoutingGrid  nx × ny × layers, per cell: cost (u32), owner net (u32)
        │
        │  Router (sigil-router::engine)  ── PathFinder iterations; per net, per connection:
        │      WaveRequest { sources, net, via_cost }
        │            │
        │            ▼
        │      WavefrontSolver::solve  ──►  CpuSolver (Dijkstra)      [reference]
        │                              └─►  GpuSolver (wgpu, WGSL)    [fast path]
        │            │
        │            ▼
        │      DistanceField → backtrace → cell path → footprints → congestion costs
        ▼
 RouteResult { tracks, vias, routed, failed }  →  Board  →  file
```

## Why a grid + wavefront

Maze routing (Lee / Dijkstra on a grid) is the oldest autorouting technique and still the
backbone of negotiated-congestion routers (PathFinder). Its inner loop — relaxing every cell
from its neighbours — is data-parallel, which is exactly what GPUs are good at. Everything
else (net ordering, rip-up, geometry) is control-heavy and stays on the CPU.

## Cost model (shared by all solvers)

Stepping into cell `c` costs `cost[c]`; changing layer additionally costs
`via_cost + via_penalty[c]` (saturating). Cells with `cost = BLOCKED` or owned by another
net (pads and their clearance rings) are walls. Neighbourhood: 4 in-plane + up/down.
Source: `sigil_router::solver::step_cost`, mirrored in `sigil-gpu/src/shaders/wavefront.wgsl`.

## Negotiated congestion (PathFinder)

Routed copper is soft: nets may overlap while they negotiate. Each routed net publishes
a *track footprint* (cells where another centre line would break clearance — exact
Euclidean test on cell centres) and a *via footprint* (cells where another net's via would
break clearance, on every layer). The router turns footprint counts into `cost` and
`via_penalty`:

```
cost[c]        = 10 · (1 + history[c]) · (1 + present · occ_others[c])
via_penalty[c] = 10 · (1 + history[c]) · present · vocc_others[c]
```

After each iteration, conflicted cells gain history, `present` grows ×1.5, and only the
nets involved in a conflict (both sides) are ripped up and rerouted. Converged = no net's
centre line in someone else's track footprint and no via in someone else's via footprint.

Grid-level clearance is not a full DRC: pads are bounding boxes, the board edge margin is
approximate, and wide tracks are checked against others' keep-outs with the default width.

## GPU solver (v0)

Parallel Bellman-Ford, "pull" form: one invocation per cell computes
`min(dist[n] + step)` over neighbours and `atomicMin`s itself. 64 dispatches per submit,
then a 4-byte `changed` flag is read back; repeat until no change. Converges to the same
fixed point as Dijkstra, so the parity test can demand exact equality.

Known inefficiencies (Phase 1): full-grid sweeps even when the frontier is tiny; buffers
re-created per expansion; one net at a time.

## Async boundary

`WavefrontSolver::solve` returns a future. On native, callers wrap with `pollster::block_on`
(CLI, desktop on a blocking thread). In the browser, wasm-bindgen turns it into a JS Promise
and WebGPU readbacks resolve on the event loop.
