# ADR-0006: Parallel PathFinder batches on CPU threads

Date: 2026-12-14 · Status: accepted (default: `batch 16`, `batch_overlap`, all cores)

## Context
A single CPU route of m68k took ~19.6 s (PathFinder 14.8 s, via clean-up 5.4 s), ~80 %
of it in A* itself; micro-tuning A* gave nothing more. The GPU path is exact but 15–20×
slower than CPU A* (z80 34 s, m68k 203 s). The machine has 10 cores (4 performance).
`sigil-router` must not spawn threads (wasm).

## Decision
- **Executor interface** (`sigil_router::parallel::Executor`): front-ends run a batch of
  tasks (`std::thread::scope` in the CLI and desktop app; `Sequential` for tests/wasm).
  `WavefrontSolver::fork` gives a blocking copy of a solver (`SyncSolver`); `CpuSolver`
  forks, the GPU does not. A `Router::with_executor` builds one worker per thread: its
  own copy of the grid costs and congestion state, brought up to date by replaying the
  iteration's committed footprint changes (copied in full only at iteration start).
- **PathFinder**: in a Jacobi batch (`batch > 1`) every net is routed against the batch
  snapshot minus its own copper, so the nets are independent. Workers pull them from the
  batch; results are committed in batch order. Output is **exactly** the one-thread
  batch loop (tested with 2, 4, 5 workers and every CPU search mode).
- **Via clean-up** with batches: candidates of a fixed group of 8 nets are searched
  against one state (on the workers if any) and accepted one by one with the usual
  checks against the state as it is then — conflict-free as before, and the same result
  for any thread count (tested).
- **Defaults**: `batch 16`, `batch_overlap` (only nets that conflicted with each other
  stay apart). Over 8 seeds: z80 mean 199.6 vias / 9 377 mm vs 196.8 / 9 361 one net at
  a time; m68k 193.4 / 26 439 vs 194.6 / 26 304 — inside the seed noise. Batch 8 was
  worse (203 / 207 vias), batch 32 slightly worse on vias.
- **CLI/desktop `auto` backend = CPU**: the CPU is faster today. `-b gpu` stays.

## Consequences
- z80 default 3.9 → **2.2 s**, m68k 19.6 → **9.3–9.6 s** on 10 threads (4 threads:
  10.2 s), DRC 0/0; GPU output still identical to CPU.
- `--attempts N` runs attempts with 1 thread each (cores go to attempts): z80 `-a 10`
  181 vias, 9 203 mm, score 0.966 vs Freerouting in 14.9 s; m68k `-a 10` 162 vias.
- Results depend on the batch size, not on the thread count or machine.
- `Router` gained a public field (`executor`): struct literals need it.

## Tried and dropped
- **Exact speculation in the classic order** (`batch 1`): route the next W nets in
  parallel, keep a result only if its searches touched none of the cells the nets
  committed before it changed (A* reads only costs of cells it touches, so kept results
  are exact). Correct — a test failed without the validation — but 33–85 % of
  speculations were rejected and every thread count was *slower* than one thread: an A*
  search touches ~10 % of the grid and every net's footprint changes cross the board.
- Reordering for distance between nets: ADR-0002 already measured ~1.5 nets per batch
  with disjoint boxes on z80 — too little parallelism.
