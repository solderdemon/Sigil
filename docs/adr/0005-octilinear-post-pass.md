# ADR-0005: Octilinear post-pass on routed copper

Date: 2026-12-14 · Status: accepted (default on, `RouteOptions::smooth`, `--no-smooth`)

## Context
Grid routes are orthogonal polylines through cell centres. After restarts (seeded net
orders, `sigil_router::optimize`) z80 had fewer vias than Freerouting (188 vs 194) but
+8 % length and more bends: Freerouting has 30 % of its length on 45° segments, we had
none. 45° steps in the search (ADR-0003) cost vias, and with a bend cost (ADR-0004)
~60 s on z80 for no better result.

## Decision
- A **geometric post-pass** (`sigil_router::smooth`) on the emitted tracks, independent
  of the grid and of the solver (so CPU and GPU results stay identical).
- Per net and layer, the tracks are split at fixed points — degree ≠ 2, vias, pad
  centres, ends of other tracks lying on a segment — and at points inside an own pad,
  into chains. Each chain is rewritten greedily from its start: the farthest vertex
  reachable by an **octilinear connection** (one 45° leg + one straight leg, either
  order) shorter than the chain replaces the vertices in between; then remaining 90°
  corners get the largest 45° chamfer that fits (full, ½, ¼ of the shorter leg).
  No joint turns by more than 90° (no acute angles).
- **Clearance** is checked on the real shapes with `drc::ClearanceIndex`, which shares
  the DRC's distance code and tolerances and is updated as chains change, plus
  `clearance + width / 2` from the board edge. Only new segments are checked: a
  shortened old segment lies inside the old capsule.
- **Connectivity**: a rewritten chain must touch every own pad the old one touched (a
  path may cross a pad without a vertex on it), else the chain is left as it was.
  A test fails without this guard.
- The pass repeats while it gains ≥ 1 mm (moved copper frees room); on z80 the second
  pass adds 6 mm, the third nothing.

## Consequences
- z80 default: 9 934 → **9 340 mm (+1.3 % vs Freerouting)**, bends 2 299 → 1 404
  (Freerouting 2 144), DRC 0/0, time unchanged (the pass takes milliseconds). With
  `--attempts 10`: 188 vias, 9 358 mm, score **0.992** (< 1: better than Freerouting on
  the via/length mean) in 11.9 s. m68k: 27 965 → 26 664 mm (−4.7 %), DRC 0/0.
- The router's grid no longer describes the output copper exactly; anything that reads
  the grid state after routing (none today) must not assume it.
- The remaining length gap is topology (detours chosen by PathFinder), which a local
  pass cannot fix.

## Not done
- Moving vias or chain end points, pushing neighbours aside (shove), any-angle segments.
- Merging collinear segments across fixed points inside pads (z80: ~50 such splits).
