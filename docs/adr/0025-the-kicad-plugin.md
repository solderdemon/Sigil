# ADR-0025: The KiCad plugin routes a copy of the board file

Date: 2026-12-27 · Status: accepted

## Context

The way through a DSN and a session takes five steps in two programs, and a DSN leaves out rules (ADR-0024). A user who does not know about `--kicad-board` gets
worse routes than those that we measure. KiCad runs Python plugins inside the PCB editor.

## Decision

- The plugin writes a copy of the board as it is on the screen, with its `.kicad_pro`, to a temporary folder and runs `sigil route COPY.kicad_pcb --remote` on it.
  No DSN: the importer reads all rules, and there is one way to measure and to use Sigil.
- `--remote` is the interface: lines of JSON with `progress` and one `result` on stdout, lengths in nm, layers and nets by name, only the new copper. A line on
  stdin, or its end, stops the route and keeps what there is. So nothing goes on if KiCad ends.
- The plugin adds the tracks and vias itself, all or nothing, as one step that KiCad can undo, and fills the zones.
- One package for all systems, with their binaries in it: nothing to install besides.
- The SWIG API, not the new IPC API: it is there in KiCad 8 to 10 and needs no Python packages. KiCad will drop it; `router.py` has all calls but those of the window.
- Drawn copper without a net is a pad without a name in the model: every part of the router and the DRC keeps clear of it already. Where such copper touches pads of
  exactly one net and leaves one of them no free side (the feed of an antenna), the view of the router (`router::view`) gives it that net; the DRC does not.

## Consequences

- The importer now has to be right about everything, as the DSN was. The first run over sixteen boards found four things it got wrong: windows in rule areas, curves
  and panels on `Edge.Cuts`, rings around unplated holes, and coarse arcs.
- Tested by hand with KiCad 10 on macOS. Windows, Linux and older versions of KiCad are untested.
