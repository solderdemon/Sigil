# ADR-0003: 45° steps on the routing grid

Date: 2026-12-13 · Status: accepted (opt-in, `RouteOptions::diagonal` / `--diagonal`)

## Context
Freerouting's z80 result has ~30 % of its track length on 45° segments; ours had none.
Diagonal segments do not run through cell centres, while all our clearance machinery
(pad rings, net footprints) tests cell centres and relies on orthogonal segments between
lattice points being exact.

## Decision
- **Cost model** (`solver::step_cost`, `WindowProblem::cd`): with `RoutingGrid::diagonal`
  the plane is an 8-neighbourhood. A 45° step into a cell of cost `c` costs
  `c + ⌊29c/70⌋` (≈ `c·√2`, integer arithmetic that cannot overflow, also in WGSL) plus
  `diag_extra[layer]`. `step_cost` takes the `from` cell.
- **No corner cutting:** a 45° step is allowed only if both cells it cuts past,
  `(from.x, to.y)` and `(to.x, from.y)`, are passable for the net. Then the diagonal lies
  in a square of four passable centres. A pad (or wide-net) keep-out cannot reach into
  that square: each side of the square is an orthogonal segment already proven clear
  (median formula of `RoutingGrid::track_keepout`), and the keep-out region is convex
  with a width `2d` larger than the square's diagonal `p·√2` — so it would have to touch
  a side. The router checks `2·d_min > p·√2` and disables 45° steps (with a warning) if
  a user-set pitch breaks it. Pad rings stay the same size.
- **Net-to-net clearance:** any point within `d` of a segment of length `L` is within
  `√(d² + (L/2)²)` of one of its ends. Cells on a path next to a 45° step get footprints
  of that radius (`L = p·√2`) for track–track and track–via distances. Because conflicts
  are checked in both directions, the *diagonal* side's widened footprints cover every
  case: their vertex near our diagonal, our via near their diagonal (`track_via` equals
  `via_track`). Widening every via footprint as well was tried first and made routing
  clearly worse (it also hit nets with no diagonals at all).
- **A\***: octile distance, `min_step · (max − min) + diag_cost(min_step) · min`,
  admissible and consistent.
- **GPU**: `wavefront.wgsl` and `sweep.wgsl` do not implement 45° steps yet (the sweep
  kernel needs two more line directions per round), so `GpuSolver` returns an error for
  diagonal requests instead of a field that differs from the CPU.
  (Update: both kernels do 45° steps since version 0.1, cell for cell like the CPU.)

## Consequences
- Validated by the built-in DRC: every z80 and m68k run with 45° steps (any diagonal
  cost) is 0 violations / 0 shorts; tests cover lockstep parity, A* = Dijkstra and
  window = grid with diagonals, and DRC-clean routing past tight pad rows.
- Quality, z80 (CPU, DRC 0/0; Freerouting 194 vias, 9 220 mm):

| `--diagonal-cost` | Iter. | Vias | Length | Diagonal | Bends | Note |
|---|---|---|---|---|---|---|
| — (no 45°) | 16 | 203 | 9 934 mm | 0 | 2 299 | default, score 1.062 |
| 0 | 28 | 366 | 9 822 mm | 4 721 mm | 4 553 | |
| 0.6 (80 it.) | 21 | 269 | 9 142 mm | 2 513 mm | 3 077 | |
| 0.9 (80 it.) | 22 | 220 | 9 469 mm | 1 918 mm | 2 812 | score 1.081 |
| 1.0 (80 it.) | 63 | 216 | 9 371 mm | 1 746 mm | 2 572 | score 1.065 |
| 1.0 (40 it.) | 40 | 256 | 8 882 mm | 1 597 mm | 2 554 | 2 nets unrouted |
| 1.5 | 22 | 194 | 10 198 mm | 48 mm | 2 554 | score 1.053 |

  m68k (Freerouting not measured): no 45° 191 vias / 27 965 mm; cost 1.0: 221 / 26 185
  (−6 %); 0.9: 236 / 26 493; 1.5: 230 / 28 159. All 2.5–3× slower on the CPU (8
  neighbours, more iterations).
- Reading: 45° steps cut length by 6–10 %, but every setting that uses them adds vias
  and bends, and negotiation is noisier (results jump between neighbouring settings).
  Above a cost of ~1.1 a diagonal is never cheaper than an L-turn and they almost
  vanish. Without a **bend cost**, many equal-cost paths become staircases
  (diagonal–straight–diagonal). So 45° stays opt-in, and the next quality step is a
  bend-aware search (direction in the search state) or a post-pass that chamfers
  corners and pulls staircases straight.
