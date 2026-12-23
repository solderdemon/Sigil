# ADR-0022: Differential pairs are laid first

Date: 2026-12-22 · Status: accepted, only with roles of nets (`--intent`, ADR-0021); off with `--no-pairs`

## Context

The two nets of a pair (USB, MIPI, HDMI, Ethernet) should run side by side and be about equally long. The router connects one net at a time;
of the length of all pairs on 10 dev boards 10 % had the other net next to it. A price for distance to the partner would not hold them together
through negotiation, pushing and clean-up, all of which move single nets.

## Decision

`sigil_router::pairs` runs before the router, on the board without other new tracks:

- `intent::pairs` finds the pairs by name, also `Net-(U1-UD+)`, which KiCad makes from a pin. Pads of both nets within 4 mm are a *port*;
  the ports of a pair are joined by a shortest spanning tree.
- Between two ports A* looks for a centre line on a lattice of its own (45° turns, all signal layers) and tests both real tracks with
  `ClearanceIndex`. The gap is the clearance of the nets. A change of layers is two vias side by side, straight before and after.
- The first net has to stay on its side, so the two never cross.
- Where the pads are too crowded to be left side by side, the pair begins at a *free end* 0.7 to 4 mm away. The router sees a small pad there
  and connects it; what then hangs in the air is cut off (`pairs::trim`).
- The result is copper that was there before (ADR-0008): the router goes around it and no later pass moves it.
- A pair must not cost a connection. First come *drafts*, negotiation only: what stays open is routed as if there were no pairs, on the copper of
  the draft; the pairs hit by that are put back one at a time, and those without which it does not work are laid again around it. A pair that
  finds no other way, or is open itself, is left to the router. Up to six rounds; the draft with the fewest open connections gives the pairs for the
  full route. If that still leaves nets open, the board is routed without pairs, too, and the better one wins (no pairs only if they cost a
  connection). If a time limit ends the full route early,
  the best draft is the result where it has fewer open connections.
- All searches together stop after 1.2 million states, so that the pass ends without a clock (WASM has none here).

`sigil bench` reports `pairs`: number, vias, length, coupled length (the other net on the same layer within 1.5 × width and gap) and
the difference in length.

## Results, first version

Before pairs could move; then one in the way made the router drop all pairs near the open net, or all of them.

`--intent auto` with and without `--no-pairs`, one board per family that has pairs, seed 0, 20 s limit:

| | Coupled | Difference in length | Vias | Length | Open |
|---|---|---|---|---|---|
| 10 dev boards, 31 pairs | 10 → 63 % | 158 → 100 mm | 924 → 889 | −1.9 % | 17 → 29 |
| Holdout, 21 pairs | 74 → 84 % | 130 → 67 mm | 1007 → 978 | +1.0 % | 93 → 88 |

No holdout board got worse. The 12 open connections on dev are on two boards that the limit stopped (Issue732: CM5 1 → 9, RoyalBlue54L 16 → 20).
CM5 (18 pairs, 6 layers) is not only short of time: without a limit it is complete without pairs (245 s), but keeps 5 open connections with them
after 8.5 minutes. The router then started again without pairs; that run was cut off at 9 minutes, so its end has not been seen.

KiCad: usb-to-uart (coupled 15 → 60 %, vias 10 → 5 or 6, length +16 %) and tigard (53 → 72 %, vias 82 → 85 to 88) have 0 open, 0 errors, 0 warnings.

## Results, pairs that move

Same boards, 20 s limit, two at a time instead of five; dev without CM5:

| | Coupled | Difference in length | Vias | Length | Open |
|---|---|---|---|---|---|
| 9 dev boards, 13 pairs | 4 → 40 % | 70 → 29 mm | 690 → 651 | +0.5 % | 21 → 11 |
| Holdout, 21 pairs | 74 → 84 % | 128 → 67 mm | 978 → 995 | +1.5 % | 88 → 75 |

Issue297 keeps its pair now (96 % coupled). No board that finishes within the limit got worse. Open connections are no measure here: nearly all are on
boards that the limit stops, and one holdout board had 32 to 54 of them without pairs from run to run (second holdout run: 71 → 75 in all).
CM5 (18 pairs): 5 open connections after the first draft, 1 after three pairs have moved, in 50 s; 87 % coupled, difference in length 91 → 16 mm.
A draft without any pairs leaves 1 open as well, so the pairs no longer cost anything there. But the long clean-up closes that one without
pairs and not with them (1 left). So a run without a limit still ends without pairs (9.5 minutes); one stopped after 60 s has them, with 1 open
(1 without pairs after 20 s).

Tried and dropped, no gain on CM5: keeping a place free for a net that only other nets crowd out (the drafts went on around 1 open, each time
another net), and giving up single pairs at the end (nothing to give up, as the draft without pairs is no better).

KiCad on usb-to-uart and tigard as before: 0 open, 0 errors, 0 warnings.

## Consequences

- Pairs move only between drafts. In the full route they are fixed, and pushing (ADR-0013) does not touch them.
- A dense board pays for the drafts and probes (about 50 s on CM5), most others under a second.
- Not done: length matching (no meanders), the gap and width for an impedance (neither file says it), pairs whose pads are more than 4 mm
  apart, and pairs that have tracks already. In a BGA (PocketBone) the router still prefers one via to two, and most of the pair is lost (11 %).
- The desktop app and WASM do not ask for roles, so they lay no pairs yet.
