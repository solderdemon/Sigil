# ADR-0013: Moves that push other nets aside

Date: 2026-12-15 · Status: accepted

## Context
After the negotiation everything was done one net at a time against fixed copper: the via
clean-up, and the second try of connections that were given up to a conflict (ADR-0012). A net
that could lose three vias if its neighbour moved by one track kept them. Via counts of one
board therefore differed by ±15 % with the net order, and restarts were the only cure.

## Decision
`engine::shove`: a *move* routes one net (or joins one loose piece of an incomplete net) with
the copper of others as a cost, not as a wall. The nets it runs into are then repaired: only
their paths that are in the way are taken out and searched again, and they may push others in
turn. Copper placed in the move weighs 8× more than other copper, and twice that each time its
net has to move again, so the nets do not just swap places.

- A move is taken only if nobody is in conflict at the end, no net misses more connections
  than before, and the nets together are better: fewer missing connections, then a lower sum
  of vias × value + length. Otherwise nothing changes. It is given up as soon as the nets
  moved so far have lost the gain, or at a limit of searches and nets.
- Clean-up: 2 passes against fixed copper, up to `push_passes` (4) of moves over all nets with
  vias, 1 pass against fixed copper. Salvage: moves for each piece cut off by a conflict, with
  a larger budget.
- Moves are tried in groups of 8 against one state, on the workers if there are any, and
  committed in order if they still fit (ADR-0006): the result does not depend on the threads.
- On boards with planes, when the clean-up leaves more pads cut off than there were before it
  (DRC), it is done again without moves.

## What the settings do
Tuned on z80 (6 seeds), m68k (4) and 19 dev boards (2). The price of foreign copper matters
most: at 10 a net crosses everybody and the move fails at the limit, at 300 it pushes nobody; 50
is best on all three groups. Repairing only the paths in the way beat routing the pushed net
from scratch (z80 190 → 174 vias). Larger limits than 12 nets / 24 searches gain little.

## Consequences
- Mean vias, old → new: z80 216 → 173 (7 seeds), m68k 204 → 161 (4 seeds). Third-party boards,
  2 seeds: dev −11 % and −9 %, holdout −5 % and −5 %; length +0.3…+1.0 %; no board worse.
- Connections: dev 356 → 353 and 395 → 382, holdout 727 → 725 and 725 → 725. Most of what is
  still open is not a conflict but a pad that could not be left, which pushing cannot help.
  (Part of that was the import, not the pads: see ADR-0014.)
- A single run takes about 1.5× as long (z80 2.4 → 3.9 s, m68k 9.5 → 14.4 s). `--push-passes 0`
  gives the old result.
