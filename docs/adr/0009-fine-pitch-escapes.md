# ADR-0009: Exact escapes from fine-pitch pads

Date: 2026-12-15 · Status: accepted

## Context
On DAC2020 bm01 (TQFP, 0.5 mm pitch, 0.35 mm pads) Sigil routed 63 of 99 nets, with the same
36 failing for every seed. Between the neighbours of such a pin the legal strip for a
centre line is 0.05 mm (about 0.02 mm with the grid's safety margin), and the grid pitch is
0.2 mm: whether a pin could be left depended on where it fell on the grid. Changing the
pitch only changes which pins fail (0.1 mm: 30 / 99; 0.05 mm: 75 / 99 in 67 s).
Where a pin could be left, the track inside its pad could be off the axis and too close to
the next pin (6 clearance violations).

## Decision
- A pad is **sealed** if no cell chain leads from it out of its net's pad rings to a free
  cell or to a place for a via. Only sealed pads are treated specially.
- A sealed pad gets **escapes** (`engine::escape`), up to one per axis direction and layer:
  straight copper on the pad's axis, then a 45° jog onto the nearest cell that is not
  sealed. Every escape is checked on the real shapes (`ClearanceIndex::track_fits`), also
  against the escapes of other nets.
- The escape's cell is the pad's terminal. The search does not know about escapes, so the
  cost model is unchanged and every solver, GPU included, gets them for free. A used
  escape is in the net's footprints and in its output copper.
- Cells in pad copper where a track would be too close to another net's pad are blocked.

## Consequences
- bm01: **99 / 99 nets, DRC 0 / 0** in 1.2 s; GPU = CPU. Also complete now: bm08,
  KiCad complex_hierarchy; bm05 39 → 46 / 47, bm06 17 → 25 / 26, bm11 26 → 30 / 35.
- Boards without sealed pads route exactly as before: z80 and m68k byte-identical.
- bm10 went from 59 / 63 nets with 10 violations to 58 / 63 with none.
- A net wider than the strip still fails: there is no neck-down. (Since ADR-0012 the escape may
  be as narrow as the default width, and rows of pins are tried in several orders.)
- 45° steps (`--diagonal`, opt-in) need wider gaps than 0.5 mm pitch leaves; some nets
  stay in conflict there (bm01 91 / 99).
