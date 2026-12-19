# ADR-0012: A conflict or a closed pad costs a connection, not a net

Date: 2026-12-15 · Status: accepted

## Context
Only half of the third-party boards came out complete. The failures on the dev set had two
causes in common:

- **The negotiation stopped learning.** `present` grew ×1.5 per iteration without a bound.
  After about 30 iterations any overlap cost the cap of a cell, whatever its history, so the last
  conflicts moved around for ever (Issue039: 22 or 23 nets in conflict from iteration 35 on,
  also after 150).
- **Whole nets were thrown away.** One pad without a way out, or one conflict at the end, and the
  net was left out, on both sides of the conflict. A ground net with 60 pads and one closed pad
  was 60 open connections.

## Decision
- `present` is bounded (`present_max`, 300) and the history decides from there. The budget is
  200 iterations instead of 40, but the loop ends after `stall_iterations` (40) without a new
  low in the number of conflicts.
- A net is routed in pieces: when the search finds no way to the remaining terminals, it
  starts again from one of them (`Found::open` counts the missing connections).
- When conflicts are left, `engine::salvage` takes out single paths, the one with the most
  opponents first, until there is none, and then searches their nets again with all other
  copper as walls. After that the routing has no conflict, so the clean-up always runs.
- `RouteResult::failed` now means "something of this net is missing". Its copper is in the
  result.
- Escapes (ADR-0009): rows of pins without any room to spare are tried in several orders,
  since the jogs fit only one after the other. A wide net may be necked down to the default
  width in its escape. A pad over the board edge is reached at the inner part of its copper.

## Consequences
- 113 dev boards: 1 731 → 384 open connections, 22 boards better, none worse; 74 holdout
  boards: 1 940 → 821, 15 better, none worse. No new clearance violation in either.
- z80 and m68k converge before the bound matters: byte-identical, same speed.
- Boards that cannot be solved take longer: up to 200 iterations instead of 40
  (RoyalBlue54L 5 → 25 s).
- About 290 of the 384 are in the files: components outside the outline (Mini Auto Pilot),
  overlapping pads of different nets (RelayModule, qfn-garland), and a panel with two
  outlines, of which we read the first (Issue034).
- A necked-down piece and the net's wide track can meet at 45° (a DRC warning): smoothing
  does not merge tracks of different width.

## Update 2026-12-19: negotiate again
When connections were given up to conflicts, the negotiation runs again from the salvaged routing: the
history stays, `present` starts low again. At most `renegotiations` (3) times, and only while fewer
connections are missing; otherwise the routing from before is put back. Boards that converge are not
affected.

- FHT-8086, 2 seeds, without the clean-up: 71 and 77 → 57 and 57 open. With `present` left where it ended the
  nets hardly move: 63 after four rounds.
- m68k-030-cpu with GND and +5V planes: 2 of seeds 0–7 were incomplete after a conflict, both are complete now.
- 31 third-party boards with open connections, 2 seeds, without the clean-up: dev 639 → 637 open, holdout
  1401 → 1400; 3 better, none worse. Most of what is open there is in the files. 150 random crowded boards, with
  the clean-up: 104 → 51 open, 43 better, none worse.
- "Not worse" holds for the negotiation. The clean-up connects some pieces by chance, so the end can still
  differ by one either way.
- Cost: up to four negotiations on boards that cannot be solved (FHT-8086: about 4× the time before the clean-up).
- Tried and dropped: the same second try with a low `present` for pads that are cut off from a plane
  (`settle_planes`). It helped neither of the two seeds that end that way.
