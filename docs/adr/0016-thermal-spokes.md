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
  to isolated island`): those where one track counts as a spoke, because then islands do not.
- **Last, what the count needs** (added 2026-12-16), for pads that are still starved. These are joined on
  another layer, and the error is about copper that leads nowhere. In this order:
  a track that leaves the pad, on any layer, is cut where KiCad then counts it; or the tracks that
  count are cut so that none does and two spokes into islands are enough; or a track is laid from the
  pad into the island, also on top of the spoke that is there. The first two change no copper. The
  third makes KiCad count two joints where there may be one: meant only for islands, whose
  joint carries nothing. Pads with one spoke into copper that is joined are not helped this way.
- **Where the layer has no room, another one has** (same date): a track of the pad counts on any layer
  if it ends where the fill has copper. So the last resort is a cut in such a track, or a short one from the
  pad into a pour of the net on another layer. Real copper, and the pad is joined better by it, but not on
  the layer in question. It is also tried where the count rests on spokes KiCad may see otherwise: shared
  with a neighbour, into islands only, or into copper so near that we see no spoke and KiCad one.
- **A stitch comes after everything that needs no via** (changed 2026-12-18). The order is now: cuts, spokes and
  bridges on the layer; cuts and tracks on another layer; a stitch; cuts that only make the count right. Before, a
  through-hole pad on a closed island got a via even where a short track on the other layer, into a pour of the
  same net, was enough. An island that is not stitched hangs on its pad alone, and the pad is joined on the
  other layer. Pads on one layer only still get their via.
- **Among several attempts, starved pads count before vias** (`quality::best`).
- **The fill gives a spoke where KiCad does** (same date): its end has to be covered by copper, the pen need
  not fit in the direction of the spoke. We missed spokes between close tracks, and with them the pads.
  And a track counts only if it touches the pad and does not end over copper that KiCad removes
  because nothing is joined to it.

## Tried and dropped
- A cost for tracks on the spokes of pads in pours (1, 2, 4, 8 cells), and the existing cost for
  vias at spokes extended to pours: no effect beyond noise over 8 boards and 3 seeds.
  Most starved pads are on islands, and what closes an island is rarely on the spoke itself.

- Stitching every island there is, also of pads with enough live spokes: 2–3 % more vias and as
  many starved pads (54 → 59).
- Counting a track as joined to a fill only by its ends, as KiCad does, and cutting tracks that cross an
  island: 54 → 53, no difference. Such islands hardly exist.
- Spare spokes for pads with one whose end our fill covers only just: no effect (13 → 14). The pads
  KiCad still reported were not these.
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
- With the last step and the better count: 24 KiCad boards, seeds 0 and 1: 19 + 28 → 11 + 16 starved
  thermals, vias the same, 0 new open. z80 over 3 seeds 9 → 2, 6502-handheld (seed 0) 5 → 0.
- With the other layers (2026-12-17): 24 KiCad boards, seed 1: 16 → 12, seed 0 (used for tuning): 13 → 5.
- With stitches after tracks on another layer (2026-12-18): 18 KiCad boards, seeds 0–2, the same routes before this step:
  2773 → 2524 vias, 23 → 22 starved, 0 open, no other errors. Trying the cuts that only please the count before a
  stitch, too, saved 4 more vias in 1681 (seeds 0 and 1), and leaving islands of pads that are not starved alone another 7: not
  worth less real copper.
  Our fill will never match KiCad's to the last pad; `kicad_check.py --tries N` lets KiCad choose.
- What is left is mostly where our count is one too high: spokes that foreign clearance makes too
  narrow for KiCad, and neighbouring pads that share a spoke (z80-lite). Our fill is sampled. Computing
  the ends of spokes from real distances instead matched KiCad no better (151 against 154 of 178 pads on
  6502-handheld) and left as many errors.
- Full zones on inner layers that KiCad marks as `signal` are where many of them are. With
  `--plane-layer`, v9958video has none at all.
