# ADR-0016: Thermal spokes

Date: 2026-12-15 · Status: accepted

## Context
KiCad's DRC reports pads in a pour that are left with fewer than two thermal spokes as errors.
On eight boards with pours it found 192 in three seeds each of Sigil's results; Freerouting's
z80 has none. Our own check was a poor guide: it found 33 on z80 where KiCad found 11, only 4 of
them the same. All of them were on signal layers, where tracks cut the pour.

## Decision
- **Spokes of round pads are diagonal**, as KiCad draws them; those of all other shapes go along
  the axes (`Fill::spokes`). We had all of them on the axes. This also changes which pads the
  router takes to be joined to a plane.
- **The DRC counts as KiCad does** (`sigil_core::thermal`, after KiCad 10's
  `drc_test_provider_zone_connections.cpp`): spokes into copper that touches something else of
  the net, spokes shared with a neighbouring pad, and tracks of the net that leave the pad, on any
  layer, and end on the fill. Spokes into an island that touches only this pad do not count.
- **A last step adds spokes** (`sigil_router::spokes`, off with `--no-add-spokes`): a track that
  leaves the pad is cut where it enters the pour, or a short track is added in a free direction,
  or a bridge of up to 10 mm leads from an island to other copper of the pour. Only copper of the
  pad's own net, never where it would push back another net's pour. All or nothing per pad.
- The zone's thermal gap is an option (`--thermal-gap-mm`), like its clearance: a DSN has neither.
  `scripts/kicad_check.py` passes both.

## Tried and dropped
- A cost for tracks on the spokes of pads in pours (1, 2, 4, 8 cells), and the existing cost for
  vias at spokes extended to pours: no effect beyond noise over 8 boards and 3 seeds.
  Most starved pads are on islands, and what closes an island is rarely on the spoke itself.

## Consequences
- The routes stay as they were: same vias, 0.02–0.25 % more track. Boards without pours are
  byte-identical (z80 and m68k in `examples/`).
- KiCad, 8 boards, 3 seeds: 192 → 126 starved thermals, nothing else new. By board very
  different: flat_hierarchy 8 → 0, m68k-audio 4 → 0, but z80 39 → 33.
- What is left is mostly pads on islands that tracks of other nets close completely. They are
  connected on another layer. Only moving those tracks would help, or not drawing the tracks of the
  net in the first place: pours as connections (ROADMAP).
- Full zones on inner layers that KiCad marks as `signal` are where many of them are. With
  `--plane-layer`, v9958video has none at all.
