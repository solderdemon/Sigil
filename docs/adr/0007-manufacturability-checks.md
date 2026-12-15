# ADR-0007: Manufacturability checks in the DRC

Date: 2026-12-14 · Status: accepted

## Context
The goal is a board that can be ordered without surprises, not only "0 clearance
violations, 0 unconnected". The DRC checked copper-to-copper clearance and connectivity
only. Specctra DSN from KiCad carries no board-edge, hole-to-hole or annular-ring rules.
A first run of broader checks found real defects in Sigil's output that the old DRC
passed: on m68k a track 0.2 mm from the board edge and two vias of one net 0.2 mm apart
(drills overlapping, after a one-cell jog between layer changes), and on both boards
track segments drawn twice or meeting at 45° at T-junctions (from the octilinear
post-pass). Freerouting's z80 result passes all the new checks.

## Decision
- `DrcReport::issues` lists manufacturing / quality issues with an `IssueKind`.
  **Errors** (make `is_clean` false, so `bench --strict`, restarts' `quality::best` and
  router tests reject them): `EdgeClearance`, `HoleSpacing` (via drills, any nets),
  `AnnularRing`, `DanglingTrack` (track end touching nothing of its net),
  `WeakConnection` (the only link between two parts of a net is a graze: the thinner
  item's centre line does not reach the other's copper). **Warnings**: `UselessVia`
  (joins < 2 layers), `AcuteAngle` (< 90° between tracks of a net, outside pads).
- New `DesignRules` fields with fab defaults, used when the input has none:
  `edge_clearance` 0.3 mm (low-cost fabs' minimum for milled edges; KiCad's default is
  0.5), `hole_to_hole` 0.25 mm, `min_annular_ring` 0.1 mm.
- The router keeps them by construction: the grid blocks track centres closer than
  `edge_clearance + width / 2` to the edge (true distance to the polygon, was a 4-point
  test with the copper clearance), vias and wide tracks get edge bans in `PadBans`;
  `vias::merge_close_vias` merges same-net vias whose drills are too close (one through
  via joins all layers); the smoothing pass checks angles against the other tracks at a
  chain's fixed ends, using real pad shapes.

## Consequences
- Some routing room near the edge is gone: z80 default 220 vias / 9 571 mm (was 213 /
  9 371 — inside the seed noise), `-a 10` unchanged (181 / 9 203); m68k `-a 10` 177
  vias (was 162). Results that were "clean" before may now be reported unclean.
- The checks still trust the importer (pad shapes, outline); pad drills are not in DSN,
  so pad-hole spacing is not checked. Pad–pad and pad–edge are placement, not checked.
