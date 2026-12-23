# ADR-0021: What a net is for

Date: 2026-12-22 · Status: accepted as a prototype, off by default (`--intent`)

## Context

A netlist says what is connected, not why. Freerouting and Sigil treat `+3V3`, a clock and an LED alike, apart from their net
class. The user wants Sigil to differ by understanding the circuit, perhaps with a language model. A language model should not draw tracks:
that takes exact geometry, which the router has. It could say what a net is for.

## Decision

- `Net::role` (`sigil_core::intent::NetRole`): ground, power, clock, differential, fast, analog, signal, slow. `intent::guess` finds it from
  the name; pairs need both halves on the board.
- `sigil intent BOARD` prints the roles as JSON. A person or a language model may correct the file and give it back with `--intent FILE`. Sigil
  itself calls no service and needs no network.
- A role is never a rule. Clearances and minimum widths are those of the board, so a wrong role costs quality, not correctness.
- What a role does now: tracks of ground and power grow up to three times their width where the clearance allows (`sigil_router::widen`),
  long ones piece by piece. The DRC has the last word; nets that get new faults keep their width.
- `sigil bench` reports vias, length, the least length (45° spanning tree) and the resistance (length over width, in squares) per role.

## Results

`--intent auto` against none, one board per family, seed 0, 6 s limit; resistance in squares:

| | Ground | Power |
|---|---|---|
| 50 dev boards | −38 % | −26 % |
| 44 holdout boards | −53 % | −48 % |

Vias, length and all other nets stay as they are; no board has more open connections, violations or errors (warnings 939 → 948).
KiCad on solderdemon_6502-handheld: 0 open, 0 errors, 0 warnings, tracks from 0.2 to 0.6 mm.

## Tried and dropped: nets that matter first

Clocks, pairs, fast and analog nets had their own via price, a weight of 2 to 10 when moves are compared, an earlier turn, and could push others for
length alone. On dev their vias fell (36 → 28), their length rose by 2 %; on holdout vias stayed (11 → 10) and length rose, too. A weight of 10
did the same as 4: other nets are not what makes these nets long. A dearer via buys vias with length, as everywhere.

## Consequences

- The board JSON has an optional `role` per net.
- Not done: the desktop app and WASM do not ask for roles. A language model has not been compared with the name rules yet; 56 % of the nets on
  the dev boards have names made by the tool (`Net-(U1-Pad3)`), where only the parts around them could tell.
- The factor of three is a choice, not a current calculation: a DSN does not say how much current flows.
- Next where roles could matter: pairs laid side by side, which needs a search for two tracks at once (done: ADR-0022).
