# ADR-0020: Exact pad outlines

Date: 2026-12-22 · Status: accepted

## Context

`PadShape` knew rectangles, rounded rectangles and discs, along the axes and centred on the pin. Every other pad became the
rectangle around the pin that covers it: a TO-92 pad whose copper is off its hole, the pins of a QFN turned by 45°, solder
jumpers. That is safe, but it closes room that is there, and as a judge our DRC reported faults that are none: 67 against
Freerouting on two boards. 37 of 199 corpus boards have such pads.

## Decision

- `PadShape::Polygon { points, grow }`: a closed polygon relative to the pad's position, grown by `grow` with round corners, like
  `Keepout`. A turned rounded rectangle is its four inner corners and its radius; two points are an oval, one is a disc.
- Pads that the three old shapes describe keep them, so ordinary boards route as before.
- The position of the pad stays the pin, where tracks end. `Pad::reach` says how far the box goes to each side of it.
- The old rectangle remains where a DSN pad has different shapes on its layers, or where the pin is not on the copper.
- A pad narrower than the grid pitch can lie beside the centre of its cell, where a track would end next to it. Such a pad
  is treated as sealed and gets an exact escape (ADR-0009).

## Consequences

- Corpus: 17 boards better, none worse; z80 and m68k unchanged. Numbers in the ROADMAP log of 2026-12-22.
- The board JSON has a new kind of pad shape, `polygon`, which readers of it have to know.
- `PadShape` is no longer `Copy`.
- Thermal spokes go along the axes from the pin also for turned pads; KiCad may place them otherwise. Not checked.
- `custom` and `trapezoid` pads in `.kicad_pcb` files are still taken as their `size`, which can be too small.
