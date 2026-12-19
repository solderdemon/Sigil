# ADR-0015: A net's next search continues the last one

Date: 2026-12-15 · Status: accepted · Updated: 2026-12-19 (below)

## Context
Three dev boards took nearly half of the time of all 112. Measured on them:

- A net grows pin by pin, and each pin was a new search from the whole tree. Two nets with 380
  and 374 pins (Issue420) took nearly all of the negotiation, and while they ran the other
  threads waited: a batch is over when its longest net is.
- In the moves of ADR-0013 about half of the time on that board went into footprints: discs of
  cells around every cell of a path, put in one list and sorted, again on every layer.
- The A* bound ignored layers, so with the high via cost of the clean-up searches spread far.

## Decision
Faster, with the same copper as before:

- `WavefrontSolver::solve_more`: the new path becomes a source at distance 0 and the search goes
  on with the cells still open. Distances only get shorter, so what is there stays an upper
  bound and the nearest target comes out exact. Only `CpuSolver` does it; the default searches
  again. Not with windows, bend costs, or a solver that takes batches (GPU).
- Targets drop out and the bound grows. Keys of open cells are then too low, which is
  harmless: a cell that comes up with an old key is put back with the new one.
- The bound adds a layer change if the target is not on this layer, else the steps against the
  layer's direction or a layer change, whichever is less. It stays consistent.
- Footprints are runs of cells along x; via footprints are worked out for one layer.

## Consequences
- Corpus, seeds 0 and 1: vias, length, open connections and DRC counts the same as before on all
  112 + 74 and 113 + 73 boards (SES files byte-identical on the 7 compared); no board more than
  20 % slower. Sum of times: dev 474 → 280 s and 646 → 433 s, holdout 616 → 430 s and
  368 → 232 s.
- Alone on the machine: Issue420 49 → 14 s, LogicBoard 58 → 25 s, m68k 14.2 → 10.5 s, z80
  4.0 → 3.1 s; `-a 10` z80 25.5 → 16.9 s, m68k 119 → 79 s.
- **Issue103 gains little: 132 → 108 s.** It never converges (165 iterations), its searches are
  of nets with few pins through congested areas, and each batch waits for its longest one: 4
  threads take 123 s, 10 take 110 s.

## Tried and left out
- Coarser heap keys: about 3 % at best, slower when too coarse.
- `--stall-iterations 20` and larger batches on Issue103: 57–147 s with 26–37 open connections
  instead of 28. That is one board and one seed; the defaults stay.

## Update 2026-12-19: the bound knows the layers in between
m68k-030-cpu with planes on both inner layers took 156 s, of them about 110 s in the clean-up. A profile says: A* searches, not the check of every
change against the planes (about 2 % of the samples of busy threads). Even with the first point below, the searches that join pieces in the clean-up
visited 144 000 cells on average, without the planes 60 000, and a third of all cells were on the closed inner layers,
where a via only passes.

- The bound counts every layer change to get to a layer with a target, not one, and knows that a closed layer takes no tracks.
  On an empty grid it is the exact cost; a test checks that against Dijkstra.
- A via goes on through closed layers at once instead of through the heap.

The copper is byte-identical on 18 dev boards (seed 1), 16 holdout boards (seed 0), m68k and the board with planes. That one: 156 → 111 s, 2293 →
1688 G cycles. PocketBone-BGA400 79 → 48 G cycles; z80, m68k and four more dev boards 1–10 % fewer.

The exact bound alone made two-layer boards up to 7 % slower, as it is more work per cell. Keeping the ways from a layer in a
form that the two-layer case computes with SIMD, and picking the boxes that are left instead of working them out again, won that back.
