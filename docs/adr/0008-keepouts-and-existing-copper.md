# ADR-0008: Keep-outs and copper from before routing

Date: 2026-12-15 · Status: accepted

## Context
The DSN importer dropped keep-outs, and the router ignored tracks and vias already on the
board: a z80 with a keep-out on both layers got 114 wires with a point inside it and a
"clean" DRC; one foreign track on the demo board gave 16 shorts. Neither is acceptable in a
replacement for Freerouting.

## Decision
- `Board::keepouts` (`sigil_core::Keepout`): polygon with holes, grown by a radius (so it
  also covers discs and wide lines), layers, and separate flags for tracks and vias. From
  DSN: `keepout`, `wire_keepout`, `via_keepout` in the structure and in footprint images.
  An unsupported shape is an import **error**, never dropped. Copper in `(wiring)` without
  a known net becomes a keep-out.
- Copper keeps the board's default **clearance** from a keep-out, not just out of it. This
  is needed for non-plated holes, which KiCad exports the same way as rule areas; for rule
  areas it is stricter than KiCad. The DRC checks the same (`IssueKind::Keepout`, error).
- Copper on the board before routing is **fixed**: a hard obstacle like a pad (grid owner
  ring, via and wide-track bans), never moved or removed. Vias also keep drill spacing
  from existing vias of their own net.
- Pads that existing copper joins are one terminal, and cells inside that copper are valid
  ends for new tracks of the net. Only real overlaps join, as in the DRC. A net that is
  complete is not routed (and not counted in `routed`).
- No change to the cost model, so every solver, GPU included, gets this for free.
- A session file holds the whole routing: `apply_ses` **replaces** tracks and vias, as
  KiCad's import does, and `to_ses` writes the existing copper too.

## Consequences
- Boards without keep-outs and copper route exactly as before (z80 220 vias / 9 571 mm,
  m68k 215 / 26 431).
- Routing a board that is already routed now adds nothing; callers that want a fresh
  result must clear `tracks` and `vias` first.
- Existing copper cannot be ripped up, also when DSN marks it `(type route)` and not
  `(type protect)`. Gaps in dense off-grid copper (Freerouting's, at minimum spacing) may
  have no free grid cell: such nets are reported as failed. A finer `--pitch-mm` helps.
- A pad inside a keep-out cannot be reached; its net is reported as failed.
