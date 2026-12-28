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
  distance by itself (`nets::Spacing`), so one of every two footprints is enough.

## Consequences
- Boards with one clearance and at most two widths route exactly as before: z80 and m68k are
  byte-identical.
- 113 dev boards of the corpus: 1 902 → 1 738 violations (the rest came with the boards);
  74 holdout boards: 3 better, none worse. In neither set does the router add a clearance
  violation any more.
- A pin that is too tight for its net's class is now left unrouted instead of routed with a
  violation. Neck-down is the real answer (ADR-0012, ADR-0014).

## Update 2026-12-16: the via of a class
A class can name its own via (`use_via`; `Net::via`, `Board::via_of`). The SES import of KiCad takes
the diameter from the session but the drill from the class, so one via for all nets gave holes too close to tracks and
to each other, and rings too thin, that our DRC could not see.
- The via is part of the rule class. The base via bans are for the smallest diameter and drill
  of all nets; nets with another via have bans of their own.
- Footprints: every net has room for the smallest via. Of two nets with the same clearance, the one
  with the bigger via looks after the pair of vias, and a net whose via is not the smallest after its via and
  the other's tracks. So a few big vias do not make every net keep more distance.
- Vias added for thermal spokes (ADR-0016) have the size of their net, too.
- Boards whose nets all have the same via route exactly as before.
