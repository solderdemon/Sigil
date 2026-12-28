# Design decisions

Why Sigil works the way it does, in the order in which it was decided. Each record has the context, the decision and what followed from it, with
measurements, also of what was tried and dropped. Numbers are from the day they were written; for those of today see the [benchmarks](../benchmarks.md).

In the records, *dev* and *holdout* are two halves of a set of third-party boards: Sigil is tuned on the first only, and a change counts if the second agrees.

| | Decision | Date |
|---|---|---|
| 0001 | [Rust + wgpu + Tauri + wasm-bindgen](0001-stack.md) | 2026-12-12 |
| 0002 | [Batched, windowed sweep search for the GPU path](0002-batched-sweep-gpu-routing.md) | 2026-12-12 |
| 0003 | [45° steps on the routing grid](0003-45-degree-steps.md) | 2026-12-13 |
| 0004 | [Bend cost with (cell, direction) search states](0004-bend-cost.md) | 2026-12-13 |
| 0005 | [Octilinear post-pass on routed copper](0005-octilinear-post-pass.md) | 2026-12-14 |
| 0006 | [Parallel PathFinder batches on CPU threads](0006-parallel-pathfinder-batches.md) | 2026-12-14 |
| 0007 | [Manufacturability checks in the DRC](0007-manufacturability-checks.md) | 2026-12-14 |
| 0008 | [Keep-outs and copper from before routing](0008-keepouts-and-existing-copper.md) | 2026-12-15 |
| 0009 | [Exact escapes from fine-pitch pads](0009-fine-pitch-escapes.md) | 2026-12-15 |
| 0010 | [Copper planes](0010-copper-planes.md) | 2026-12-15 |
| 0011 | [The larger clearance of two nets, per rule class](0011-clearance-between-net-classes.md) | 2026-12-15 |
| 0012 | [A conflict or a closed pad costs a connection, not a net](0012-incomplete-routings.md) | 2026-12-15 |
| 0013 | [Moves that push other nets aside](0013-pushing-nets-aside.md) | 2026-12-15 |
| 0014 | [Ways out of pads around corners, and layers and pads as they really are](0014-ways-out-around-corners.md) | 2026-12-15 |
| 0015 | [A net's next search continues the last one](0015-continued-searches.md) | 2026-12-15 |
| 0016 | [Thermal spokes](0016-thermal-spokes.md) | 2026-12-15 |
| 0017 | [Full zones on inner signal layers](0017-full-zones-on-signal-layers.md) | 2026-12-15 |
| 0018 | [Where the grid starts](0018-where-the-grid-starts.md) | 2026-12-15 |
| 0019 | [Progress and early stop](0019-progress-and-early-stop.md) | 2026-12-18 |
| 0020 | [Exact pad outlines](0020-exact-pad-outlines.md) | 2026-12-22 |
| 0021 | [What a net is for](0021-what-a-net-is-for.md) | 2026-12-22 |
| 0022 | [Differential pairs are laid first](0022-differential-pairs.md) | 2026-12-22 |
| 0023 | [A finer grid where the usual one does not reach the pins](0023-finer-grid-for-small-pins.md) | 2026-12-24 |
| 0024 | [Rules that a DSN does not carry, and narrower tracks where room is missing](0024-rules-a-dsn-does-not-carry.md) | 2026-12-25 |
| 0025 | [The KiCad plugin routes a copy of the board file](0025-the-kicad-plugin.md) | 2026-12-27 |
| 0026 | [Routing a selection](0026-routing-a-selection.md) | 2026-12-28 |
