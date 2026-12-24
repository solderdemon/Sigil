# ADR-0023: A finer grid where the usual one does not reach the pins

Date: 2026-12-24 · Status: accepted

## Context

The pitch of the grid is (track width + clearance) / 2, whatever the pins are like. Between small pins the room for the centre of a
track can lie between two lines of that grid. Such connections are open however long the router runs: on DAC2020 bm11 it left 7
open, Freerouting 2. Escapes (ADR-0009) help at pads, not in gaps further on.

## Decision

- In the first iteration other nets are only a price, so what has no way then has none on this grid. If there is such a net, the nets
  concerned are searched alone on grids with a half and a quarter of the pitch (`engine::pitch`), and the route starts again on the coarsest
  grid that reaches the most. If none reaches more, it goes on as before.
- Prices in cells (vias, bends) and search windows are multiplied by the same factor, so that they mean the same in mm.
- No finer grid of more than 4 million cells. Nothing of this where a pitch is asked for (`--pitch-mm`, `pitchMm`).

## Results

Seed 0, 20 s limit, one board per family. A finer grid on 3 of 75 dev and 6 of 61 holdout boards; fewer open connections on 8 of these 9, more on
none (bm11 7 → 4, holdout 62 → 45 in all). Every other board that finishes has the same result as before.

## Consequences

- The boards concerned take longer (bm11 3.0 → 6.3 s; Natural Tone hits the 20 s, 4.0 s before). Others with a net that no grid reaches pay for the tries.
- bm11 still has 4 open, Freerouting 2.
- Tried and dropped: a finer grid also where all pins are reached but nets stay open for lack of room (a draft on it, and a full route
  if that connects more; up to a million cells). It started on 4 of 75 dev boards and helped none. The turned QFN that suggested it has
  0 open with 0.0467 mm, but 2 with an exact quarter (0.04675 mm) and 1 with another seed on the usual grid: chance, not the pitch.
- One pitch for the whole board. A grid that is finer only around small pins would cost less.
