# ADR-0026: Routing a selection

Date: 2026-12-28 · Status: accepted

## Context

Most people lay the critical tracks by hand and want help with some of the rest. Sigil only knew the whole board. Whole nets are the wrong unit: whoever selects a
chip does not mean all of ground.

## Decision

- **The unit is the line that KiCad draws between what is not joined yet.** The pieces of a net are joined by a shortest tree; the lines of it that end at a selected
  pad are routed. A line that ends at a track belongs to the nearest pad of that piece, one that ends in a plane to no pad.
- **The router does not know about it.** `engine::select` gives it a board where the pieces that these lines join keep their net and every other piece is a net of its own.
  A net of one piece is complete, so its copper is an obstacle like any other. Search, clean-up, DRC, pairs and the finer grids need no exceptions. Afterwards the copper
  gets its real net back.
- Pieces that a pour on a signal layer joins are not open, but the router does not rely on such pours (ADR-0017). As nets of their own they are not joined with tracks.
- Planes and full inner zones are repaired if a new via cuts them, also those of other nets, but only copper that joins something stays. There is no second route with cheap
  tracks in the zones (ADR-0017): without them as planes, all their nets would be routed.
- `RouteOptions::only` holds indices of pads. On the command line it is `--net NAME` or `--pads FILE`, a list of names, nets and places in nm, as names are not unique.
  The plugin collects the pads of selected footprints, pads, groups and tracks.

## Consequences

- Without a selection nothing changes: z80, vesc-bldc4 and rp2040-stamp give the same files as before.
- KiCad, 14 selections on pico-ice, vesc-bldc4, bitaxe-ultra and esp32-evb: no new clearance errors, copper only of the selected nets. A chip with 48–66 pads takes 2–8 s.
- **New tracks cut pours on the outer layers.** What these joined at the selected pads is routed in up to two more rounds and counted as a connection of the selection. Elsewhere it
  stays open, and the plugin says how much that is (vesc-bldc4 8, esp32-evb 17). KiCad counts it, before and after, with the zones filled anew both times: our fill is coarser (22 instead of
  9 on vesc-bldc4), and zones that were out of date hid it all.
- **A selection does not think of the rest.** Its copper is fixed for later routes. pico-ice is complete in one go (74 s); with U3 routed first, a route of the whole board left 30 connections
  open. esp32-evb, two selected chips first: 23. Select what has to come first, not chip after chip.
- One connection that cannot be made in a tight place can take up the time limit, as on a whole board.
