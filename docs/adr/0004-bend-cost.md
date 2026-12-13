# ADR-0004: Bend cost with (cell, direction) search states

Date: 2026-12-13 · Status: accepted (opt-in, `RouteOptions::bend_cost` / `--bend-cost`;
CPU A* only)

## Context
A distance field over cells cannot price a turn: the cost of the next step would depend
on how a cell was entered. ADR-0003 left 45° steps opt-in because without a bend cost
equal-cost paths become staircases. Freerouting's z80 has 2 144 bends; we had 2 299.

## Decision
- **Cost model** (`solver::turn_cost`, `RoutingGrid::bend_cost`): an in-plane step pays
  `bend_cost` per 45° of turn from the previous in-plane step (90° = 2×, 135° = 3×).
  The first step out of a source turns for free. A via costs no turn and **keeps the
  direction**: a corner made through a via pays like any other corner. The first
  version reset the direction at a via, which made vias a "free turn" and added vias.
- **Search states**: (cell, slot). With 45° steps the slot is one of 8 directions or
  `NO_DIR` (9 per cell; U-turns are not allowed). On the orthogonal grid the slot is
  only the **axis** (H, V, `NO_DIR`: 3 per cell): every turn there is 90°, and an
  in-plane reversal would revisit a cell, so it is never on a shortest path. Through a
  via a reversal is possible and counts as straight there.
- **CPU A\*** (`CpuSolver::solve_bends`): the same A* and stopping rule as without bends,
  on states. The heuristic depends on the cell only and turns cost ≥ 0, so it stays
  consistent. `DistanceField::states` holds every state's distance, bit-inverted so the
  array is lazily zeroed memory. `dist` is the minimum over a cell's states.
  `engine::backtrace` walks states (straight first, then the lowest slot).
- **Radix heap** for both CPU searches (monotone integer keys). Pop order among equal
  keys changed, but the A* stopping rule makes the output independent of it: z80
  default 6.1 s → **3.9 s**, m68k 31.6 s → **19.3 s**, routes identical.
- **GPU and sweep solvers refuse** a bend cost (`sweep::no_bends`): `WindowProblem` and
  the WGSL kernels have no direction states. TODO(phase 1).
- Tests: the bend field against an independently written Dijkstra over explicit
  compass directions (orthogonal and 45°), backtraced paths cost exactly their
  distance, A* = full field with bends, straighter paths on noisy costs, DRC-clean
  routing, GPU/sweep refusal.

## Tried and dropped
- A direction-aware heuristic (exact minimum turns to each target on a free plane, or
  one via instead): consistent and exact, but it pruned nothing measurable and made the
  search ~6 % slower. Turns are small next to path costs.
- A per-cell heuristic cache, and carrying `g` in binary-heap entries: both slower
  (memory traffic and wider entries). The radix heap was the real gain (−35 %).

## Consequences
z80, CPU, DRC 0/0 in every run (Freerouting: 194 vias, 9 220 mm, 2 144 bends):

| `--bend-cost` | Vias | Length | Bends | Iter. | Route | Score |
|---|---|---|---|---|---|---|
| 0 (default) | 203 | 9 934 mm | 2 299 | 16 | 3.9 s | 1.062 |
| 0.5 | 215 | 9 961 mm | 1 704 | 18 | 8.7 s | 1.094 |
| 0.8 | 233 | 10 123 mm | 1 711 | 17 | 7.3 s | 1.149 |
| 1.0 | **177** | 10 064 mm | 1 533 | 16 | 7.8 s | **1.002** |
| 1.2 | 189 | 9 797 mm | 1 485 | 17 | 7.4 s | 1.018 |
| 1.5 | 228 | 10 101 mm | 1 318 | 17 | 8.6 s | 1.135 |
| 2 | 207 | 9 880 mm | 1 325 | 13 | 8.3 s | 1.069 |
| 3 | 215 | 10 210 mm | 1 196 | 19 | 9.1 s | 1.108 |
| 1, 45° cost 1, 80 it. | 230 | 9 390 mm | 1 922 | 25 | 60 s | 1.102 |

m68k (no Freerouting baseline): default 191 vias / 27 965 mm / 4 485 bends / 19.3 s;
bend 0.5: 197 / 28 019 / 3 301 / 40 s; 1: 212 / 27 586 / 2 989; 2: 205 / 27 955 / 2 545.

- The **stable effect is on bends**: −30…−50 % on z80 and −26…−43 % on m68k, at about
  the same length. Bend cost 1 already has far fewer bends than Freerouting (1 533 vs 2 144).
- **Via counts are noise**: neighbouring settings give 177, 189, 233 on z80. Any
  change in tie-breaking sends negotiation down another path. Read single-run via
  differences of ±15 % as noise: the default's 203 vs Freerouting's 194 sits inside it.
  The best single run (bend 1: score 1.002, 0.912× Freerouting's vias) is luck until
  something makes it reproducible.
- The search is about 2× slower (3 states per cell, more equal-cost ties). With 45° steps it is
  ~60 s (9 states) and no better than without bends.
- So the bend cost stays **opt-in** and the default route is unchanged (only faster).
  Next levers: make via counts less noisy (several seeds/orders, keep the best), and a
  geometric post-pass (chamfer corners, pull staircases straight) for 45° without the
  9-state search.
