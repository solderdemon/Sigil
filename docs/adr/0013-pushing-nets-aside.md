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

## Update 2026-12-16: more kinds of moves
solderdemon_6502-handheld came out with 276 vias where Freerouting has 156. More passes of the
same moves gained nothing: they end in a local minimum. The passes now differ, three kinds at two
prices make a round of six:

- The price of foreign copper alternates between 50 and 30: where one finds nothing more, the
  other does (handheld, 3 seeds: 278 → 248 vias).
- `Move::Net` routes a whole net again, `Move::Via` takes out only the paths that use one via and joins
  what falls apart (278 → 259 on its own).
- `Move::Around` takes out the paths of *all* nets within 5 or 10 cells of a via, and lays them again
  one after the other, the net of the via first. Whether it pays is asked only when all of them
  have had their turn (handheld 245 → 223, dev boards −4 %).
- In all but the last round a move may make things worse by up to 100 cells of length, half a
  via. On the dev boards 0 → 30 → 100 gave fewer vias each time, at the same length. A net that comes back
  on its old way does not count as a move.

`push_passes` is 18 now; it stops after three passes in a row with few moves. Means of 3 seeds:
handheld 278 → 205 vias, z80 176 → 124. 26 dev boards, 2 seeds: 6645 → 5940, open 33 → 32.

A higher via cost from the start gives fewer vias still (handheld 205 → 198 at 120), but now and then
leaves a connection open on other boards, so the default stays at 30 and `--attempts` tries up to 4×.
Without a preferred direction in the clean-up: no difference. The price is time, see the ROADMAP log:
quality was put first on purpose.

## Update 2026-12-18: the clean-up and the planes
A via makes a hole in every plane, and can cut a pad off from one. This was only looked at after the whole clean-up, and then
everything was done again without pushing. Now, on boards with planes, each change (of the passes against fixed copper, too) is
committed only if no more connections are missing than before it (`Goal::max_missing`). The limit only goes down: what a
change happens to connect stays connected. So the clean-up cannot make the planes worse, and the second run is gone.

That takes a connectivity check of the whole board per committed change, 20 ms on a board of 95 nets. Checking once per pass
and trying the halves of a bad one again took three times as long.

## Update 2026-12-18: the slack falls slowly
On the handheld no net stood out against Freerouting's result: the vias too many were in other places with every seed,
so the passes were stuck in a local minimum. Two changes:

- The slack of a move starts at 200 cells, one via in the searches, and falls evenly to 0 over five rounds (200, 150, 100,
  50, 0). It was 100, 100, 0. `push_passes` is 30 now (was 18).
- Where moves are compared, a via counts 1.75 times what it costs in the searches (`VIA_VALUE`).

Sums over 8 dev boards and 2 seeds, vias and processor time: before 1118 and 525 s; slack 200, 100, 50, 0: 1090, 648 s; seven
rounds: 1022, 999 s; a via worth 1.75: 1099, 503 s; both, four rounds: 1046, 617 s; both, five rounds (200, 130, 70, 30, 0): 1023,
725 s; as built: 1031, 728 s. The better of two seeds, for twice the time: 1064. One setting alone is within the noise, the
trend over all of them is not.

Did not help: a higher start with three rounds (1115), a third price of 15 (1095 for 674 s), clearing 8 and 20 cells around a via
(1156), larger limits of searches and nets for moves of single nets (1136).

Not tuned on: 10 KiCad boards, 2 seeds: 563 → 525 vias, length +0.9 %, time +29 %. KiCad's DRC on all 18 boards: 1681 → 1556, starved
13 → 12, nothing open. 168 third-party boards, seed 0: dev 2326 → 2258, holdout 1109 → 1098, open connections the same.

## Update 2026-12-19: no rounds for nothing
When a round of six passes ends with as many vias as it began with, the passes go on with the last round, the one
without slack, instead of the next. Passes of one kind that move little never ended it on some boards: every other kind still took
moves that gain nothing. Not simply the end: on Mars-64 the fourth round gains nothing and the last one two vias.

- 17 dev boards, 5–60 s each, 2 seeds: 1703 and 1699 vias, both as before; 349 → 321 s and 298 → 285 s.
- 16 holdout boards, seed 0: 1389 vias, as before; open connections and errors the same.
- m68k-030-cpu with GND and +5V planes, 4 seeds: 14, 23, 14 and 20 passes; before, they were still going after 20 to 23.
  Seeds 0 and 1 lose no via by it (6 and 10 removed).
- z80 and m68k gain in every round: nothing changes, 17 and 50 s.

## Update 2026-12-22: a via costs 100 in the clean-up
`cleanup_via_cost` was 200 cells. That gave far fewer vias than Freerouting, but longer tracks (median +12 %). The user chose the balance
of 100: about the same length, and on most boards still fewer vias. Not on solderdemon_6502-handheld: 153 → 195
in KiCad (0 open, 0 errors), where Freerouting has 156. `--cleanup-via-cost 200` gives the old one.

| 200 → 100 | Vias | Length |
|---|---|---|
| 53 dev boards, one per family | 906 → 1005 | −1.9 % |
| 46 holdout boards | 608 → 642 | −2.5 % |
| z80, mean of 3 seeds (Freerouting 194, 9 220 mm) | 120 → 138 | 9 519 → 9 169 mm |
| m68k-030-cpu, mean of 2 seeds | 90 → 153 | 26 763 → 26 015 mm |

No board has more open connections, violations or errors. z80 takes about 35 % less time, m68k about 17 % more. The price is highest on m68k: 12 mm
saved per via there, 19 on z80. `SLACK` stays at 200 although it was meant as one via: with 100 two holdout boards got more errors.
