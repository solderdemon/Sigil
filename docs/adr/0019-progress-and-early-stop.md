# ADR-0019: Progress and early stop

Date: 2026-12-18 · Status: accepted

## Context
A route takes from a second to a minute, most of it the clean-up. Front-ends could neither show
how far it is nor end it, and the WASM library blocks its thread all the while, so a caller
could only throw the worker away, with everything found so far.

## Decision
`Router::with_watch` takes a callback (`Watch`). The router calls it between batches of nets or
moves with a `Progress`: stage, pass, done / total of the pass, open connections, conflicts, vias.
`ControlFlow::Break` ends the route early, and is asked for only once. This is cooperative: no
threads, no clock in the router, so it works in wasm. Front-ends bring the clock.

A stopped route is still a result: nets whose turn never came count as open, conflicts are
resolved by giving up connections, as after a negotiation that failed (ADR-0012), and
`RouteResult::stopped` is set. The last steps (smoothing, spokes) still run,
but pads that vias cut off from a plane are not routed again and stay open.

A watch that never breaks changes nothing in the result.

The choice between attempts (`optimize::Attempt`, `optimize::best`) moved from the CLI to
`sigil-router`, as the WASM library needs it, too.

## Consequences
- CLI: `--time-limit SECONDS`; WASM: callback and `timeLimitMs` of `routeJson`.
- The end comes after the limit: the batch in progress and the last steps are finished first.
  z80 with a limit of 3 s: 3.05 s, complete and clean, 177 vias instead of 129.
- With a time limit the result depends on the speed of the computer. Without one it stays the
  same for a seed.
- There is no overall percentage: how many passes are to come is not known beforehand.
- Desktop: a Stop button, and a line with the stage, pass and vias while a board is routed.
