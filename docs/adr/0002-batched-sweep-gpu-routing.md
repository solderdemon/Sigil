# ADR-0002: Batched, windowed sweep search for the GPU path

Date: 2026-12-12 · Status: accepted (`sigil_router::sweep` on the CPU, `sigil-gpu/src/shaders/sweep.wgsl` on the GPU)

## Context
The GPU solver (`sigil-gpu`) is a full-grid Bellman-Ford: one dispatch relaxes every cell
of the board once, and it takes about as many dispatches as the shortest path has *cells*.
It runs one wavefront per call, re-uploads `cost`/`owner`/`via_penalty`/`dir_extra` and
reads back the whole distance field every time, and blocks on a `changed` flag every 64
dispatches. On z80 (520 × 495 × 2 cells) PathFinder makes ~4 500 searches: CPU A* needs
≈ 1.3 ms each (6 s in total), the GPU ≈ 56 ms each (250 s).

A GPU call has a fixed cost (submit + readback) of the order of a millisecond, so **no
single-search GPU kernel can beat CPU A\* on boards of this size.** The GPU only wins if
one dispatch does the work of many searches.

Prior art:
- GAMER (Lin & Wong, ICCAD 2021 / TCAD 2023): maze routing as alternating row and column
  sweeps; one sweep is a min-plus prefix scan, `O(log n)` on a GPU. 2.7× on CUGR.
- InstantGR / FastGR (global routing): batches of nets with disjoint resources routed in
  one GPU pass.
- FPGA routing on GPU (Shen & Luo, TPDS 2019): Bellman-Ford pays off only on a cut-down
  subgraph around each net (~21×). Parallel PathFinder on CPU: nets with disjoint
  bounding boxes in parallel, speculative routing otherwise.
- OrthoRoute (KiCad, CUDA): PathFinder with a GPU SSSP per net, nets in sequence — the
  approach we have today; its author reports 41 h on an A100 for an 8 192-net backplane.
  We found no router that batches negotiated-congestion detailed routing on a GPU.

## Decision
Build the GPU path around three changes, prototyped on CPU first:

1. **Directional sweeps instead of per-cell Bellman-Ford.** A round = all rows L→R and
   R→L, all columns, then layer up/down. Rounds repeat until nothing changes, so the field
   is still exact (same fixed point as Dijkstra; `sweep::tests::full_field_matches_dijkstra`).
   Rounds ≈ turns + layer changes on the shortest paths, not cells: our per-layer
   preferred directions (H/V) make long straight runs the common case.
2. **Windows.** Each search runs in the bounding box of sources + targets plus a margin;
   if no target is reachable there, it is repeated on the whole grid. Weakness found by
   the prototype: when the only *conflict-free* detour leaves the window but a congested
   path exists inside it, the fallback never fires and negotiation cannot succeed. The
   window must grow for a net that stays in conflict (as VPR grows bounding boxes).
3. **Batches against one congestion snapshot** (`RouteOptions::batch`, Jacobi PathFinder).
   Every net of a batch is routed with only its *own* old copper removed: it sees the
   others' previous routes, none of their new ones; then the batch's new copper replaces
   the old. These are the semantics of routing the batch in one GPU dispatch (one window
   per net, one thread per window cell). `batch = 1` is today's sequential PathFinder.
   Two lessons from the prototype:
   - Ripping up the whole batch first (nobody sees anybody) does not converge: on z80
     batches of 8 left 37 nets in conflict after 40 iterations, batches of 32 left 64.
   - Even with Jacobi semantics, two nets that conflict and sit in one batch move away
     *together* and keep colliding (`negotiation_resolves_a_crossing_with_a_detour`
     never converges with both nets in one unconstrained batch). So nets that conflicted
     *with each other* in the last iteration go to different batches
     (`RouteOptions::batch_overlap`; on the GPU: colour the conflict graph, one colour per
     dispatch). The stricter rule "terminal boxes (+ `BATCH_MARGIN`) disjoint" (the
     default when `batch > 1`) is safe but finds little parallelism on a dense board:
     ~1.5 nets per batch on z80.

Later, on the GPU: persistent device buffers with delta uploads; backtrace on the GPU
(read back paths, not fields); per-net pad bans as a device array instead of rewriting
`via_penalty` per net (`Congestion::begin/end`); batching the via clean-up too.

## Consequences
- The CPU prototype's job is to measure rounds per search, window sizes and how much
  PathFinder suffers from batches, before any WGSL is written. Results go in the table
  below and in `examples/boards/solderdemon/README.md`.
- Windows and batches change routing results compared with sequential full-grid A*. The
  parity rule (GPU = CPU, exactly) still applies, but to the *same* request: the window
  must become part of `WaveRequest` and the batch semantics part of the engine, so the
  CPU reference implements exactly what the GPU does.
- 45° moves (planned) add two diagonal sweep directions per round.
- Sweeps along a row are sequential on CPU; the CPU fallback keeps A* for speed.

## Prototype results (z80, Apple M5, 2026-12-12)
881 net reroutes in the sequential run. "Batches" = sequential steps of a batched GPU
router (each still grows its nets' trees one connection at a time, ~5 searches per net).

| Solver | Batching | Batches | Iter. | Vias | Length | DRC |
|---|---|---|---|---|---|---|
| A* | sequential (`batch 1`) | 881 | 16 | 203 | 9 934 mm | 0 / 0 |
| A* | rip up whole batch first, 8 | — | 40 | 107 | — | 37 nets in conflict |
| A* | disjoint boxes, 8 | 581 | 16 | 221 | 9 996 mm | 0 / 0 |
| A* | disjoint boxes, 32 | 569 | 17 | 214 | 10 234 mm | 0 / 0 |
| A* | conflict pairs apart, 8 | 141 | 17 | 218 | 9 990 mm | 0 / 0 |
| A* | conflict pairs apart, 32 | **85** | 16 | 219 | 9 962 mm | 0 / 0 |
| A* | conflict pairs apart, all | 88 | 19 | 220 | 10 055 mm | 0 / 0 |
| sweep, window +20 | disjoint boxes, all | — | 20 | 252 | 9 782 mm | 0 / 0 |
| sweep, window +20 | conflict pairs apart, 32 | 82 | 16 | 231 | 9 672 mm | 0 / 0 |

m68k-030-cpu (4 layers), A*: sequential 1 189 reroutes, 15 iterations, 191 vias,
27 965 mm; conflict pairs apart, 32: **81 batches**, 15 iterations, 213 vias, 28 074 mm,
DRC 0 / 0 both.

Sweep rounds per search: mean **20.8**, max 48 (the current GPU Bellman-Ford needs about
as many dispatches as a path has cells: hundreds). No window fallback was needed.
Windows average **56 %** of the grid: a search spans the net's whole tree and every
unconnected terminal, so big nets (power, buses) cover most of the board.

Reading:
- Batching works: 10× (z80) to 15× (m68k) fewer sequential steps for the same convergence and DRC 0/0, at
  +8 % vias (219 vs 203; the via clean-up still runs sequentially) — Freerouting has 194,
  so the via gap must be closed before batching becomes the default.
- Sweeps need ~20 rounds instead of hundreds of Bellman-Ford steps.
- Rough budget for a GPU (not measured): 82 batches × ~5 searches × ~21 rounds × a few
  dispatches ≈ 30 k dispatches without CPU round-trips; at 10–20 µs each that is under
  1 s for z80, versus 6 s for CPU A*. Windows of 56 % mean each dispatch still touches
  ~half the board per net, so the batch is memory-bound: next to measure on hardware.
- Windows change routing (252/231 vias vs 219 with A* at the same batching).

### Follow-up: the window is part of the request (2026-12-12)
`WaveRequest::window` is in the shared cost model (`step_cost`), honoured by `CpuSolver`,
`SweepSolver` and the WGSL shader; the GPU parity test has a windowed case. The router
(`RouteOptions::window_margin`) owns the fallback and the growth, so every backend routes
the same way: on z80 the GPU with `--window-margin 20 --batch 32 --batch-overlap` gives
exactly the CPU result (85 batches, 219 vias, 9 962.2 mm), and the sweep solver gives
exactly the A* result at the same settings.
- Growth: needed — without it `negotiation_resolves_a_crossing_with_a_detour` never
  converges (its detour leaves a 10-cell window). But it inflates windows: on z80
  (margin 20, batches of 32) the mean window is 56 % of the grid without growth, 82 %
  growing by the margin per conflicted iteration (VPR-style, kept), 88 % doubling.
  Sweep rounds stay ~21 per search (max 65). The window must get smaller at the source:
  one connection (nearest terminal and the part of the tree near it), not the whole
  tree plus every unconnected terminal.

### Follow-up: per-connection windows (2026-12-12)
`RouteOptions::connection_window`: the window covers the unconnected terminal nearest to
the tree (Manhattan, ignoring layers) and its nearest tree cell; `window_max_margin` caps
the growth. Mean PathFinder window as a share of the grid (`pf_window_share`), margin 20,
batches of 32 with conflict pairs apart, all DRC 0 / 0:

| Window | z80 share | z80 vias | z80 iter. | m68k share | m68k vias |
|---|---|---|---|---|---|
| whole net | 80 % | 219 | 16 | 82 % | 213 |
| per connection | 37 % | 216 | 20 | 19 % | 219 |
| per connection, margin ≤ 100 | **19 %** | 221 | 18 | **12 %** | 212 |
| per connection, margin ≤ 60 | 12 % | 223 | 24 | 7 % | 221 |

- The via clean-up must search the whole grid: windowed, it cannot find via-free
  detours (m68k: 301 vias with margin ≤ 60, 221 once the clean-up is unwindowed). It is
  sequential and runs once, so it stays on the CPU path for now.
- Smaller windows cost iterations (z80: 16 → 24 at margin ≤ 60) and a few vias; margin
  ≤ 100 is the sweet spot on both boards. The batched GPU does 4–7× less work per
  dispatch than with whole-net windows.
- z80 on the current GPU solver with margin ≤ 100: the identical result to CPU (94
  batches, 221 vias, 10 139.6 mm) in 149.6 s instead of 225.5 s with whole-net windows.
- With A*, windows barely change z80 (margin 10–40, sequential: identical, 203 vias) —
  A* rarely leaves them. m68k sequential with margin 20: 230 vias vs 191, so windows do
  cost quality on 4 layers; batched (margin 20, 32, conflict pairs apart): 213 vias, as
  without windows. No search needed the full-grid fallback on either board.

### Follow-up: the WGSL kernel (2026-12-13)
- `sigil_router::WindowProblem` is the unit of work: a net's window with per-cell step
  costs as that net sees the board (own old copper removed, own pad bans lifted), its
  sources, a CPU reference `solve_sweep` and a local `backtrace` equal to the grid one.
- `WavefrontSolver::solve_batch` takes many problems; `batched()` makes the router route
  a batch in **lockstep**: round k hands the solver the k-th search of every unfinished
  net. Because a net's snapshot does not change during its batch, this equals the
  one-net-at-a-time loop exactly (`lockstep_batches_match_sequential_routing`).
- `sweep.wgsl`: three entry points (rows, columns, layer stacks), one thread per line,
  forward then backward, no atomics (lines of one pass are disjoint); the host reads a
  `changed` flag after 24 rounds, then every 8. Parity test: 25 problems incl. a
  48-round maze, equal to the CPU cell for cell.
- The via clean-up also goes through `solve_batch` (batches of one) on a batching
  solver; the old Bellman-Ford remained only for `GpuSolver::batched = false`.

| z80 | CPU | GPU (Bellman-Ford) | GPU (batched sweeps) |
|---|---|---|---|
| default (whole grid, `batch 1`), 203 vias | 6.1 s | 248.9 s | **80.8 s** |
| preset (margin 20, connection windows, ≤ 100, batch 32), 221 vias | 6.4 s | 149.6 s | 39.7 s |
| preset, PathFinder only (no clean-up) | 4.4 s | — | 14.7 s |

Identical routing in every column. Not yet faster than CPU A*, and the numbers say why:
1 556 `solve_batch` calls for 3 667 searches — **2.4 problems per call** — because a
net's connections are routed one after another (tree growth), so a batch runs as many
rounds as its biggest net has connections, and late PathFinder iterations reroute few
nets. Each call costs ~10 ms: ~33 rounds × 3 dispatches with a whole row or column per
thread, plus host round-trips, buffer creation and the CPU snapshot (`Congestion` add /
remove per net per round). Next, by expected gain:
1. Connection-based routing (route all 2-pin connections of a batch's nets at once,
   negotiate them as PathFinder does nets) — the parallelism the GPU needs. Done, see below.
2. Rows and columns as parallel min-plus scans in workgroup memory (GAMER).
3. Persistent device buffers, convergence without host reads (indirect dispatch),
   backtrace on the GPU.

### Follow-up: connection-based routing (2026-12-13)
`RouteOptions::connections` (`--connections`): a net's terminals are split into 2-pin
connections along a Manhattan minimum spanning tree between pads, and every connection of
every net in a batch is searched at once, terminal to terminal, against the batch's
snapshot. PathFinder still negotiates *nets* (footprints, conflicts, history are per net);
only the search changes. Lockstep = sequential stays exact (the test covers both modes);
the via clean-up still grows trees.

z80, preset (margin 20, connection windows ≤ 100, batch 32, conflict pairs apart), DRC 0/0
everywhere, CPU and GPU identical:

| z80 | Iter. | Vias | Length | GPU calls (PathFinder) | Problems / call | Rounds | CPU | GPU |
|---|---|---|---|---|---|---|---|---|
| tree growth | 18 | 221 | 10 140 mm | 1 556 | 2.4 | 51 024 | 6.5 s | 40.1 s |
| connections | 29 | 279 | 10 857 mm | **133** | **39** | **5 664** | 6.9 s | 34.7 s |
| tree growth, no clean-up | 18 | 277 | 9 611 mm | | | | 4.4 s | 14.9 s |
| connections, no clean-up | 29 | 351 | 10 402 mm | | | | 5.0 s | 13.6 s |

m68k, same preset: tree growth 212 vias / 28 466 mm / 15 iterations; connections 219 vias /
28 563 mm / 16 iterations (CPU 35.9 s, GPU 180.7 s, identical).

Reading:
- The parallelism is there: 12× fewer GPU calls, 9× fewer sweep rounds, 7× fewer host
  round-trips. But GPU time barely moves (PathFinder 14.9 → 13.6 s): 11.8 s of it is
  inside the kernel, 2.1 ms per round instead of 0.24 ms. Each round now walks 16× more
  cells, one thread per row/column, so the **serial line walk is the bottleneck** — step 2
  (parallel min-plus scans in workgroup memory) is next, and only now worth doing.
- With connections the via clean-up dominates the GPU call count (~900 of 1 037 calls on
  z80, one net per call): it needs batching too.
- Quality: on z80 connections cost 26 % more vias and 7 % more length and 11 more
  iterations — without Steiner sharing, connections of one net (power, buses) run side by
  side or cross each other's way. On m68k the cost is small (+3 % vias). To fix before it
  can become the GPU default: let a connection reuse its own net's copper (e.g. the net's
  previous route as cheap cells, or a second round from the partial tree).

### Follow-up: scans and dirty lines (2026-12-13)
- Rows and columns are min-plus scans (GAMER): one workgroup of 64 threads per line, 4
  cells per thread, 256-cell tiles carried left to right; a cell is the operator
  `x ↦ min(x + c, d)`, which composes associatively under saturating addition. A scan
  equals the serial walk exactly, so rounds and fields are unchanged.
- Dirty lines: a line is relaxed only if one of its cells was lowered by another pass
  since its own last relaxation (lines through a source start dirty). A relaxed line is
  closed along itself, so the skipped work was a no-op: same field after every round.
- The old kernel was memory-bound, not latency-bound (~11 G cell relaxations/s on an M5):
  every round swept every line of every problem until the slowest problem converged.

| z80, GPU | before | scans | scans + dirty | serial + dirty |
|---|---|---|---|---|
| default (whole grid) | 80.8 s | 66.3 s | **38.0 s** | 55.0 s |
| preset | 40.1 s | 34.3 s | **21.3 s** | — |
| preset, PathFinder only | 14.9 s | 13.5 s | **8.6 s** | 9.9 s |
| preset + connections | 34.7 s | 36.0 s | **20.6 s** | — |
| preset + connections, PathFinder only | 13.6 s | 19.1 s | 10.0 s | **8.6 s** |

m68k, preset + connections: 180.7 s → 117.6 s. Routing identical everywhere (CPU = GPU).
Scans pay off on long lines and lose a little on short windows; a per-line choice is a
TODO. Of the 10 s of connection PathFinder, 8.2 s are inside `solve_batch` (~62 ms per
call): buffers created per call, three cost arrays uploaded and the whole field read back
— ~10 GB through the host on z80. Next: persistent device buffers with delta uploads and
a backtrace on the GPU (read back paths, not fields); batching the via clean-up.

### Follow-up: persistent buffers (2026-12-13)
Probe of `solve_batch` on z80 (connections, PathFinder only, 133 calls): prep and upload
2.0 s, kernel loop 6.0 s, readback 0.3 s; default options (4 497 calls): 6.8 / 24.5 /
1.6 s. Transfers were not the main cost, so:
- `WindowProblem` stores the cell cost (INF when impassable for the request), the via
  penalty, per-layer direction extras and the via cost; `ch`/`cv`/`cz` are computed on the
  fly (CPU reference and WGSL, both saturating). One array less to extract, upload and read.
- Device buffers persist in `SweepKernel` and grow to the next power of two when a batch
  does not fit; each problem is written straight into them. Distances are set to INF and
  the sources' lines marked dirty by two small kernels (`init`, `seed`). One explicit
  bind-group layout serves all five pipelines.
- A backtrace on the GPU (read back paths instead of fields) is postponed: readback is
  ~5 % of the GPU time.

| z80, GPU | before | persistent |
|---|---|---|
| default | 38.0 s | **28.9 s** |
| preset | 21.3 s | 17.3 s |
| preset + connections | 20.6 s | **16.5 s** |
| preset + connections, PathFinder only (CPU 5.0 s) | 10.0 s | 7.7 s |

m68k, preset + connections: 117.6 s → 90.0 s. Routing identical.
Forcing 64 rounds in the first submit added 3 920 rounds and 1.1 s: an idle round (no
dirty line) costs ~0.28 ms, because every dispatch still launches a workgroup per line.
That fixed cost is next (dirty-line worklists with indirect dispatch, fewer host reads).

### Follow-up: worklists, a negative result (2026-12-13)
Idle rounds cost ~0.28 ms because every dispatch launches a workgroup per line just to
read its dirty flag. Tried (branch `experiment/sweep-worklists`): marking a line dirty
appends it to its kind's list (the flag dedups), a one-thread `prepare` pass turns the
list length into the indirect dispatch of the next pass, and the solve ends when all
lists are empty after a round. The indirect-arguments buffer must not be bound as
storage in the dispatch that uses it, so `prepare` writes it through its own bind group.

Alternating A/B on z80 (Apple M5), route seconds over three runs:

| | conn, PathFinder only | preset, PathFinder only | default |
|---|---|---|---|
| dirty flags | 7.6–8.6 | 7.0–7.3 | **28.3–29.2** |
| worklists | 7.6–7.8 | 7.0–7.1 | 31.9–34.3 |

Rounds and submits drop and the round-block size stops mattering, but the time does not:
two more dispatches per pass and a global atomic counter per newly dirty line cost about
what the skipped flag checks saved, and more on whole-grid problems. Not merged.
Merged instead: the three dirty-flag buffers became one, so the kernel binds 8 storage
buffers, the WebGPU default per stage (it was 10, which browsers may refuse); speed
unchanged. Run-to-run noise is up to ~10 %, so speed comparisons are made back to back.

Where this leaves the GPU path: the remaining time is relaxation work. Sweeps relax every
cell the wave can reach within the window, round after round; A* pops only cells with
`g + h` below the answer. The next lever is pruning on the GPU — a cell is not worth
relaxing once its distance plus the lower bound to the nearest target exceeds the best
target distance found so far (bounded sweeps).
