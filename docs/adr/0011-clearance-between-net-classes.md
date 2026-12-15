# ADR-0011: The larger clearance of two nets, per rule class

Date: 2026-12-15 · Status: accepted

## Context
Between two nets the larger of their clearances counts; the DRC and the smoothing pass always
did it that way. The search did not: keep-outs around pads were sized for the clearance of the
*pad's* net only, and all nets wider than the default track were treated as one class with the
widest width on the board. A net with a class clearance above the default came too close to
other nets' pads (Issue217 11 violations, CNH 37, CM5 70). z80 and m68k have the same clearance for all
nets, so they never showed it.

## Decision
- The grid and the base via bans stay as they are: the clearance of the obstacle's net, the
  default width. They are the same for every net.
- Nets that need more are grouped in **rule classes** by (track width, clearance). A class has
  its own bans for tracks and vias (`congestion::RuleClass`) around pads, earlier copper,
  keep-outs and the board edge, stored only where they differ from the base. `Congestion::lift`
  puts them in force for the net being routed. Solvers see only costs, so CPU and GPU agree
  without a change in the cost model.
- Track against track: a footprint makes room for the widest neighbour that does not keep the
  distance by itself (`nets::neighbour_width`), so one of every two footprints is enough.

## Consequences
- Boards with one clearance and at most two widths route exactly as before: z80 and m68k are
  byte-identical.
- 113 dev boards of the corpus: 1 902 → 1 738 violations (the rest came with the boards);
  74 holdout boards: 3 better, none worse. In neither set does the router add a clearance
  violation any more.
- A pin that is too tight for its net's class is now left unrouted instead of routed with a
  violation. Neck-down is the real answer (ROADMAP).
