# ADR-0017: Full zones on inner signal layers

Date: 2026-12-15 · Status: accepted

## Context
KiCad marks every layer `signal` unless told otherwise. On most boards with ground and power
planes the DSN therefore says `signal`, and Sigil drew tracks across the planes, joined GND pad
by pad, and left pads with too few thermal spokes (ADR-0016), unless `--plane-layer` was given.

## Decision
- `Board::zone_layers` finds them: inner signal layers of which zones cover at least 75 %. The
  value is not critical: on the dev and KiCad boards looked at, zones cover either over 90 % of
  an inner layer or nearly nothing.
- **Such a layer is used as a plane but stays open to tracks**: its fills connect their nets as
  those of plane layers do (ADR-0010), and a step on it costs 10 free cells more
  (`RouteOptions::zone_track_cost`, `--zone-track-cost`, `0` = off). It is an addition to
  `dir_extra`, so the cost model and the shaders are the same.
- **A complete board is worth more than whole zones.** If connections stay open, the board is
  routed again the old way, and the result with fewer open connections counts.
- **So is a board without faults** (added 2026-12-28). If the first route is complete but has errors in the DRC
  or starved pads, and 10 % or more of its track length is in the zones all the same, both ways are routed,
  too. The one with fewer violations, then fewer errors and starved pads, then fewer vias counts.
- Smoothing can cut a zone, too. If it leaves more open, it is repeated without these layers.
- The DRC takes a track end anywhere on the copper of a fill as joined, not only where the
  centre of the pen can be. It reported dangling tracks that were none.

## Tried and dropped
- Closing the layers as `--plane-layer` does. 8 boards, 3 seeds: open connections RoyalBlue54L
  8–10 → 23–27 (zones on all six inner layers), elsoff 12–16 → 17–20, rosco_m68k 0 → 1–2.
- Costs 1 and 3: more tracks in the zones and more pads cut off. 5, 10 and 20 are much alike.
- The same for zones that fill *outer* layers (costs 0 and 1, via costs 10, 30 and 100, 4 and 10
  repair rounds). Most tracks run there, so they cut the pours to pieces. 11 boards, 3 seeds: up
  to 25 % less track, but more vias (flat_hierarchy 0 → 10, m68k-gpio 59 → 100), as many starved
  pads as before, and z80 stays incomplete in nearly every run. Those nets keep their tracks.

- Both ways also for a complete route without faults (2026-12-28): on the coldfire DSN, which has most of its
  tracks already, it saved 9 vias for 1 070 mm more track, 750 mm of it in the zones.
- The connections given up to conflicts as the sign of a poor first route (2026-12-28): on pico-ice 108 of 226 were,
  but in a repair of the planes that was taken back. Repairing only the nets that were cut off, with the
  others left where they are, did not keep the conflicts from spreading either (5 → 83 nets).

## Consequences
- Tracks in the zones, mm: rosco_m68k 7 700 → 570, coldfire 5 300 → 150, v9958video 2 900 → 17,
  xosera 2 900 → 9, CM5 1 800 → 100; RoyalBlue54L only 1 100 → 650.
- More vias, because signals have fewer layers: rosco_m68k 90 → 340, coldfire 170 → 300.
- 2–6× slower on these boards, corpus +19…27 %. Boards without such layers are unchanged.
- KiCad, 3 seeds: 0 open before and after; starved thermals rosco_m68k 37 → 1, v9958video
  20 → 0, coldfire 3 → 4, xosera 19 → 26 (on the outer pours).
- More vias brought out an older gap: 10–20 `hole_to_hole` errors per run on rosco_m68k in KiCad,
  all a via next to a through-hole pad of its own net. A DSN has no pad drills, so our DRC does
  not see them. Vias now keep off such pads as if the hole were as big as the minimum ring
  allows (`PadBans`): 0 errors.
