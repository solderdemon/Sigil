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
        │      WavefrontSolver::solve  ──►  CpuSolver (Dijkstra / A*) [reference]
        │                              └─►  GpuSolver (wgpu, WGSL)    [fast path]
        │            │
        │            ▼
        │      DistanceField → backtrace → cell path → footprints → congestion costs
        ▼
 RouteResult { tracks, vias, routed, failed }  →  Board  →  file
```

With roles of nets, `pairs` first lays the differential pairs side by side; the rest treats them as copper that was there (ADR-0022).
If the first iteration finds pins that the grid does not reach, `pitch` looks for a finer one and the route starts again (ADR-0023).
`Router::route` runs the stages in order; each is a module of `sigil-router/src/engine/`:
`nets` (terminals, net order) → `negotiate` (PathFinder loop on `congestion`; nets searched
by `search`, `lockstep` or `workers`) → `salvage` → `cleanup` → `geometry` (cells → copper), then the
post-passes `vias`, `smooth`, `slide`, `widen` (only with roles of nets, ADR-0021) and `spokes`.

## Why a grid + wavefront

Maze routing (Lee / Dijkstra on a grid) is the oldest autorouting technique and still the
backbone of negotiated-congestion routers (PathFinder). Its inner loop — relaxing every cell
from its neighbours — is data-parallel, which is exactly what GPUs are good at. Everything
else (net ordering, rip-up, geometry) is control-heavy and stays on the CPU.

## Cost model (shared by all solvers)

Stepping into cell `c` on layer `l` costs `cost[c]`, plus `dir_extra[2l]` for a horizontal
or `dir_extra[2l + 1]` for a vertical step (preferred direction per layer); changing layer
instead adds `via_cost + via_penalty[c]` (saturating, so `via_penalty = INF` means "no via
here").
Cells with `cost = BLOCKED` (board edge, keep-outs) or owned by another net (pads and
copper from before routing, with their clearance rings; ADR-0008) are walls. Neighbourhood: 4 in-plane + up/down.
Source: `sigil_router::solver::step_cost`, mirrored in `sigil-gpu/src/shaders/wavefront.wgsl`.

## Goal-directed search (CPU A*)

With `targets` and `min_step` (a lower bound on every in-plane step; the router clamps
costs to ≥ `SCALE`), `CpuSolver` runs A* with `h = min_step × Manhattan distance to the
nearest target position` (exact for ≤ 256 distinct positions, else to their bounding
box). It does not stop at the first target popped (distance g*): it continues while
f ≤ g*. That finalises every target at distance g* and every cell on any shortest path to
them, so the router's choice of target (`(dist, index)`) and its backtrace see exactly the
values of the full field — CPU (A*) and GPU (full field) output stay identical.

The bound also counts the layer change or the steps against the layer's direction that are
still needed, and a growing net continues its last search instead of starting again
(`solve_more`, [ADR-0015](adr/0015-continued-searches.md)). Neither changes the result.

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

After each iteration, conflicted cells gain history, `present` grows ×1.5 (up to `present_max`), and only the
nets involved in a conflict (both sides) are ripped up and rerouted. Converged = no net's
centre line in someone else's track footprint and no via in someone else's via footprint.

If it does not converge, `salvage` takes out single connections until no conflict is left
and searches them again with all other copper as walls; pads that cannot be reached are left
out and the rest of their net is routed ([ADR-0012](adr/0012-incomplete-routings.md)). What is
still missing may push other nets aside (`shove`, below). Then the whole negotiation runs again from
there, up to `renegotiations` times, while that connects more.

With a selection (`RouteOptions::only`), `select` first makes every piece of a net that is not to be joined
a net of its own, and turns the result back afterwards (ADR-0026).

Via clean-up (after that): `present` is raised to the cap so foreign footprints are
effectively walls; each net with vias (most first) is rerouted with `cleanup_via_cost` and
kept only if it has fewer vias and is conflict-free in both directions (its line/vias
outside others' footprints, others' lines/vias outside its new footprints). Repeated
until a pass removes nothing (at most `cleanup_passes`).

Then `shove` tries each net with vias, and each via on its own, and the surroundings of each via, with foreign copper as a cost
(two prices in turn) instead of a wall; the nets in its way are repaired and may push others in turn. The whole move is committed only if
it ends without a conflict and the nets together are better off; early passes also take moves that
only make the tracks a little longer, because they make room for others
([ADR-0013](adr/0013-pushing-nets-aside.md)).

Pad keep-outs that depend on who is routing are hard and lifted only for the pad's own
net while it is being routed: `via_penalty = INF` within `clearance + via radius` of a pad
(every layer — vias are through). Nets that are wider than the default track or ask for more
clearance than others have the extra bans of their rule class (ADR-0011): between two nets
the larger clearance counts. The grid's own pad rings are sized for the pad's clearance and
the default width and use the exact pad shape plus a small margin so that the straight
segments *between* cell centres keep clearance too (`RoutingGrid::track_keepout`).

## DRC (`sigil_core::drc`)

Independent of the grid: real copper shapes (track = capsule, via = disc, pad = rounded
rectangle / disc), spatial hash, pairwise exact distances; plus connectivity by
union-find (items of a net touching on a shared layer, vias and THT pads join layers).
The router's "0 conflicts" is a claim about its grid model; the DRC is the judge.
It was validated on Freerouting's z80 result, which KiCad reports clean: 0 / 0.
`sigil drc`, `sigil bench` and `sigil route` print it.

It also checks keep-outs (ADR-0008), the real fill of copper planes (ADR-0010) and
manufacturability (ADR-0007).

Via drills against pad holes are checked only where the input gives pad drills (`.kicad_pcb`, not DSN).

Not checked yet: typed clearances (`smd_smd`), pad-to-pad (placement, not routing).

## GPU solver

`GpuSolver` has two kernels, and both give exactly the distances of the CPU:

- **Batched sweeps** (`sweep.wgsl`, [ADR-0002](adr/0002-batched-sweep-gpu-routing.md)), which the router uses: the searches of a batch run together, each in
  its own window. A round relaxes whole rows, columns, diagonals and via stacks with parallel prefix scans, and skips lines in which nothing changed.
  A bound like that of A* cuts off cells that cannot be on a path to the target. Costs stay in GPU memory, only changes are uploaded, and the path is traced
  back on the GPU.
- **Parallel Bellman-Ford** (`wavefront.wgsl`), for single full fields: every cell takes the minimum over its neighbours until nothing changes. The simplest
  correct form, and the baseline of the parity test.

A bend cost (ADR-0004) needs direction states, which the kernels do not have, so the GPU refuses such requests.

The GPU is slower than the CPU for now: 11 s against 1.7 s on z80, without the passes that push nets aside. A board gives only about two searches per batch, too few
to fill a GPU, and sweeps touch many more cells than A*. So `auto` is the CPU.

## Async boundary

`WavefrontSolver::solve` returns a future. On native, callers wrap with `pollster::block_on`
(CLI, desktop on a blocking thread). In the browser, wasm-bindgen turns it into a JS Promise
and WebGPU readbacks resolve on the event loop.
