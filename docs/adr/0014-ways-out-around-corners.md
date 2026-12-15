# ADR-0014: Ways out of pads around corners, and layers and pads as they really are

Date: 2026-12-15 · Status: accepted

## Context
After ADR-0013 the open connections on the dev boards were put down to "pads without any way
out". Looking at each of them showed three different causes, two of them in the import:

- Two boards (Box0, KiCad complex_hierarchy) have an outer layer of type `power` without a
  plane. Sigil closed it to tracks, so its SMD pads could not be reached at all.
- KiCad draws the corners of rounded pads in a DSN with a slightly larger radius, so the pads
  come out up to 1 µm too large. In rows of pins without room to spare that closes the gap.
- An escape (ADR-0009) is straight copper and one 45° jog. Some pads need one more bend, or
  need their neighbours to leave in another way.

## Decision
- **Import.** An outer layer without a plane is a signal layer, whatever its type says. Inner
  `power` layers without a plane stay closed. The size of a KiCad rounded pad is read from the
  name of its padstack, if that agrees with the outline to 0.1 µm; otherwise the outline counts.
- **Detours.** Pads that get no escape are searched again on a lattice of a quarter cell around
  the pad centre, in 8 directions, each step checked against the real shapes. First whole rows
  of pins, from either end with all jogs to that side; then single pads, moving up to 8
  neighbours' escapes. A row is only replaced if more of its pins get out.
- **A way out** is a cell from which 100 free cells, or a via, can be reached. Before, a single
  free cell between the pads was enough, and led nowhere.
- **Neck width.** `RouteOptions::neck_width` (`--neck-width-mm`) lets escapes be narrower than
  the default width, in steps of 10 µm and only when nothing wider fits. Off by default: a DSN
  does not give the minimum width of the board, and Sigil must not guess it.

## Consequences
- Corpus, seeds 0 and 1, open connections: dev 353 → 325 and 382 → 352 (12 and 11 boards better,
  0 and 2 worse); holdout 725 → 662 and 725 → 660 (7 and 7 better, 1 and 0 worse). Connections
  that were missing cost vias: holdout +3 and +5 %. Total time +7 and +5 %.
- Complete now: Box0, complex_hierarchy, CM5_MINIMA_3. RoyalBlue54L 22 → 10, bm05 3 → 1.
- bm11 keeps its 8 open connections by default (the gap is 5 µm short) and has none with
  `--neck-width-mm 0.15`.
- What is left on RoyalBlue54L is partly one pad 3 µm short at its net's width, mostly conflicts.
