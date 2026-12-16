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

- **A via stitches an island that foreign tracks close completely** (added 2026-12-16): from the
  island to copper of the net on another layer, as near to the pad as it fits, and where that is
  not enough also a short track into the copper that is joined now. It is the last resort, after
  cuts, new spokes and bridges, because it costs a via. It keeps off all pads and holes of its own
  net, never touches a foreign pour on a layer with tracks, and goes through a foreign plane only if
  the DRC finds nothing cut off.
- Pads that have *nothing but* islands get this, too, however many spokes lead there. They are
  connected on another layer and electrically fine, but KiCad reports some of them (`spokes connected
  to isolated island`). We did not find out which, so none is left where it can be helped.

## Tried and dropped
- A cost for tracks on the spokes of pads in pours (1, 2, 4, 8 cells), and the existing cost for
  vias at spokes extended to pours: no effect beyond noise over 8 boards and 3 seeds.
  Most starved pads are on islands, and what closes an island is rarely on the spoke itself.

- Stitching every island there is, also of pads with enough live spokes: 2–3 % more vias and as
  many starved pads (54 → 59).
- Counting a track as joined to a fill only by its ends, as KiCad does, and cutting tracks that cross an
  island: 54 → 53, no difference. Such islands hardly exist.
- Moving the tracks that close an island was not built: a via does it without touching other nets.

## Consequences
- The routes stay as they were: same vias, 0.02–0.25 % more track. Boards without pours are
  byte-identical (z80 and m68k in `examples/`).
- KiCad, 8 boards, 3 seeds: 192 → 126 starved thermals, nothing else new. By board very
  different: flat_hierarchy 8 → 0, m68k-audio 4 → 0, but z80 39 → 33.
- With stitches: 12 KiCad boards with pours, 3 seeds: 116 → 54 starved thermals, 0 open, no new
  errors; vias +9 % on these boards (761 → 828 with seed 0). z80 and m68k in `examples/` byte-identical.
- Boards not looked at before, KiCad: 13 with seed 0: 35 → 30, 12 with seed 1: 14 → 8; vias +3 %.
  Rosco_Hat_RAM got 2 and 0 `hole_to_hole` and 2 and 2 `hole_clearance` errors more: its GND vias are
  bigger in KiCad than in our model, which then knew one via size (fixed since, ADR-0011).
- Corpus, seed 0: starved pads dev 39 → 32, holdout 13 → 10, vias +0.2 / +0.1 %, open connections,
  violations and time unchanged.
- What is left: islands with no copper of the net above or below, and pads where KiCad's count and
  ours differ (we see 31 of the 54).
- Full zones on inner layers that KiCad marks as `signal` are where many of them are. With
  `--plane-layer`, v9958video has none at all.
