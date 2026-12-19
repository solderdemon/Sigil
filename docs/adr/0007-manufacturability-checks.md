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

## Update 2026-12-19: T-junctions, typed clearances, pad holes
- `AcuteAngle` also covers a track that ends in the *middle* of another track of its net: the
  narrower wedge beside the branch is the angle, so any branch but a right-angled one counts.
  Still a warning. z80 and m68k (Sigil's and Freerouting's z80): 0 warnings, as before. In the
  third-party copper of rosco_m68k from EasyEDA it finds 8 more (18 → 26 with its own wiring).
- Typed clearances are left out on purpose. 150 of the 195 corpus boards have some, nearly all
  `smd_smd` (and `default_smd`): pad to pad, i.e. placement, which the router cannot change and
  the DRC does not judge. The types that concern routing (`wire_via`, `via_via`, `smd_via`,
  `pin_via`, and EasyEDA's `board_outline`, `hole_to_hole`) are on 3 boards and 1 board.
  Revisit if boards come with them.
- Pad–hole spacing cannot be checked from a DSN: it carries no pad drills. It needs the
  `.kicad_pcb` importer (a later phase).

## Update 2026-12-19: DFM warnings (`ViaInPad`, `PadEntry`)
- `ViaInPad` (warning): a via whose drill overlaps a small SMD pad of its own net
  (narrow side < 2.5 × via diameter, matching the router's `via_in_pad_cost` threshold;
  large thermal pads and tabs are allowed).
- `PadEntry` (warning): a track entering a pad of its own net whose centreline is offset so
  far from the pad centre that the track width overhangs the pad's projected silhouette along
  the approach direction (`offset + width / 2 > half_perp`). On z80: Freerouting's SES has 1
  `PadEntry` and 0 `ViaInPad`; Sigil's default route (`--push-passes 0`) has 14 `PadEntry`
  and 0 `ViaInPad`.
- Teardrops cannot be represented in Specctra SES (wires and vias only) and wait for native
  `.kicad_pcb` output.

## Update 2026-12-19: pad holes from `.kicad_pcb`, exact `PadEntry`
- `Pad::drill` (optional) is the hole of a through-hole pad. The `.kicad_pcb` importer fills it;
  a DSN cannot. `HoleSpacing` (error) now also covers a via drill against a pad hole, any nets,
  where the drill is known. Of a slot the larger side counts, as a circle at the pad centre:
  conservative, except for holes with an offset (TODO).
- The router keeps vias exactly `hole_to_hole` from known holes. Where the drill is unknown it
  still assumes the largest hole the minimum ring allows (ADR-0017), so DSN boards route as before.
- `PadEntry` no longer uses the pad's projected silhouette, which missed oblique entries near a
  corner. It now takes the cross-section of the track at its end in the pad and measures how far
  that sticks out of the pad's real copper. A track wider than the pad is reported only if it
  sticks out more than it would from the pad's centre. Same routes, more warnings: z80 16 → 32,
  m68k 42 → 73, Freerouting's z80 1 → 4. The router does not avoid them yet.

