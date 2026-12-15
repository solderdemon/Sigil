# ADR-0018: Where the grid starts

Date: 2026-12-15 · Status: accepted

## Context
The grid started at the corner of the outline. Where there is room for a track between two pins,
or between pins and the board edge, but less than one grid step, it was chance whether a grid
line ran through. Issue289 FHT-8086 (EasyEDA, 0.5 mm tracks, pitch 0.376 mm) showed it: the only
way out for the lower pins of three connectors is a 0.25 mm wide lane along the edge, no line
was in it, and 13 nets could not be completed whatever the negotiation did.

## Decision
`align::grid_shift` moves the first corner of the grid out of the outline by less than one cell, per
axis. It collects the gaps between neighbouring pads, and between pads and straight board edges,
that a track of default width fits through and that are narrower than the pitch, and takes the
shift that gives most of them a line, counted once per layer. Exact, not sampled: each gap is a
range of shifts. If no shift opens more gaps than the old start, the grid stays where it was.

The pitch, the cost model and the solvers do not change.

## Tried and dropped
- A finer pitch that matches the pins (0.254 mm, with its best shift): opens nearly all gaps on
  FHT-8086, but as many connections stay open (78) at twice the time.
- On that board: history × 3, lower via and wrong-way costs, `present_max` 2 to 20, more patience.
  65–84 open; `present_max` 20 may be a little better (65–68, three runs), not looked into.

## Consequences
- FHT-8086, 4 seeds: 77–82 → 70–80 open connections (mean 80 → 75), no pin without a way out.
- Corpus, seeds 0 and 1: open connections dev 324 → 321 and 325 → 317, holdout 712 → 701 and 710 → 703;
  5 and 7 boards better, 3 and 3 worse on dev, 5 and 3 better, 2 and 2 worse on holdout. bm05 and bm10
  are complete. More than half of the boards are unchanged (z80, too). Same time within noise.
- m68k moves by half a cell: 4 seeds complete and clean, mean vias 159 → 168; `-a 10` 146 → 150 vias,
  26 611 → 26 272 mm. GPU = CPU and 1 thread = 10 on bm05, which is shifted.
- What is left of FHT-8086 is a lack of room: at y = 88 mm at least 89 nets have to cross a line with
  room for 102 tracks on all six layers. Sigil gets about 80 tracks through, 11 of them second
  crossings of the same net.
- Not seen: gaps between diagonal neighbours, at sloped edges, keep-outs, and existing copper.
