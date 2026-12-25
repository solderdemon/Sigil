# ADR-0024: Rules that a DSN does not carry, and narrower tracks where room is missing

Date: 2026-12-25 · Status: accepted

## Context

On eight popular boards that Sigil had not been developed on, KiCad found clearance errors on routes that our DRC called clean. All of
them came from rules that a Specctra DSN leaves out: clearances of single pads and footprints (fiducials), the opening in the solder mask, and the
distance of copper to holes. One board (Corne) also stayed incomplete: its class asks for tracks of 0.25 mm at pins 0.4 mm apart. Its human
layout has 0.203 mm there. For KiCad the width of a class is a default; the limit is the minimum of the board.

## Decision

- `Pad::clearance`: room that a pad asks for itself. Between two things the largest clearance counts. KiCad lets a pad ask for *less* than
  its net, too; the model does not, so there we keep more distance than needed.
- `DesignRules::hole_clearance` (0 = unknown). The DRC checks it as a larger clearance of the ring around the hole.
- `Keepout::hole`: holes without copper, and mounting holes whose copper has no net. A DSN writes both as plain keep-out circles, KiCad with the
  hole clearance already in the size of the circle, and we added ours on top. With the board at hand the circle becomes the real hole again, with
  the larger of `hole_clearance` and what the hole asks for itself. (Ultimate Hacking Keyboard: 6 → 2 open connections.)
- The search knows neither. It gets a view of the board (`router::view`) with vias as wide as their holes need, and pads that
  ask for no more than there is up to a neighbour that no track could leave on any side otherwise. The DRC judges with the real rules.
- `sigil route BOARD.dsn --kicad-board BOARD.kicad_pcb` takes these rules from the board, pad by pad by position. Net classes stay those of the DSN. A
  `.kicad_pcb` that is routed directly gets its net classes from the `.kicad_pro` next to it.
- If connections are lost to conflicts and the board's minimum track width is known and lower, everything is routed again with a default track up to
  a fifth narrower. That counts only if it connects more; then tracks get the width of their class back where there is room.

Two errors in the moves that push nets aside (ADR-0013) came to light with this: a removed path counted as a lost connection between
pads that touch anyway, and a connection that was pushed back by a net it had pushed was given up instead of looking for another way. Both are fixed, and
open connections are tried once more after the clean-up.

## Consequences

- A DSN alone gives no such rules: nothing to keep, and no second route.
- A board that needs the second route takes about twice the time.
- Tried and dropped: moves that join one connection by giving up another. Twice the time, no connection more on two boards with three seeds.
