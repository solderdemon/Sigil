# SolderDemon reference boards

Real boards from the SolderDemon hardware projects, open hardware under the [CERN Open Hardware Licence v1.2](LICENCE.hardware.txt), not under the licence of Sigil:

- `m68k-030-cpu`: © 2026 SolderDemon. The logic and the schematic of the CPU part come from rosco_m68k Classic 030, © 2019 Ross Bamford, The Really Old-School
  Company Limited and contributors ([rosco-m68k/rosco_m68k](https://github.com/rosco-m68k/rosco_m68k)). SolderDemon changed the design and laid out a new board in 2026.
- `z80`: © 2026 SolderDemon. The DUART, the UART header and the SD wiring derive from rosco_6502 by Ross Bamford and contributors.

They are Sigil's benchmark set: the target is to route them completely, with clean DRC,
many times faster than Freerouting.

Files are Specctra DSN exported from KiCad 10, i.e. exactly what Freerouting receives.

| File | Board | Copper | Nets | Footprints | Pads | Status |
|---|---|---|---|---|---|---|
| `z80.dsn` | SolderDemon Z80 Mainboard r1 | 2 | 114 | 56 | 434 | routed by Freerouting (baseline below) |
| `m68k-030-cpu.dsn` | SolderDemon m68k 030 CPU (MC68030, 32-bit SRAM) | 4 | 181 | 77 | 858 | unrouted — the 4-layer stretch goal |

Rules in both: track 0.2 mm, clearance 0.2 mm (SMD-SMD 0.05 mm), via 0.6/0.3 mm.

## Freerouting baseline — z80.dsn

Freerouting 2.4.1, Apple M5 (10 cores), from `z80.freerouting-swarm.json` and its log:

| Run | Settings | Wall time | Unconnected | DRC errors | Vias | Length |
|---|---|---|---|---|---|---|
| deep | `-mp 40` | **210.8 s** (auto-route stage 208.1 s) | 0 | 0 | 194 | 9 219.9 mm |
| via-cheap | `-mp 20 via_costs=30` | 163.2 s | 2 | 2 | 182 | 8 987.0 mm |

`z80.freerouting.ses` is the accepted "deep" result: the quality reference to compare
against (via count, total length, DRC).

## Sigil progress

| Date | Version | z80 nets | DRC | vias | length | CPU | GPU | Note |
|---|---|---|---|---|---|---|---|---|
| 2026-12-12 | 0.1 greedy | 68/95 | — | 157 | 5 033 mm | 2.4 s | 8.4 s | no rip-up, full-grid GPU sweeps |
| 2026-12-12 | 0.1 PathFinder | **95/95** | 89 (2 shorts) | 367 | 9 922 mm | **31.8 s** | 183.8 s | 21 iterations, 3 881 expansions; identical CPU/GPU output; DRC measured afterwards |
| 2026-12-12 | 0.1 DRC-clean | **95/95** | **0 / 0 unconn.** | 370 | 9 736 mm | 32.4 s | 194.7 s | pad keep-outs for vias and wide tracks; 17 iterations, 3 909 expansions |
| 2026-12-12 | 0.1 A* | **95/95** | **0 / 0** | 370 | 9 736 mm | **3.5 s** | 194.7 s | CPU A*, identical output; 44 M heap pops (was 201 M) |
| 2026-12-12 | 0.1 via clean-up | **95/95** | **0 / 0** | **203** | 9 934 mm | 6.0 s | 248.9 s | preferred direction (0.5), via cost 30, 4 clean-up passes at 200; identical CPU/GPU output |
| 2026-12-12 | 0.1 batch prototype | **95/95** | **0 / 0** | 219 | 9 962 mm | 8.4 s | — | `--batch 32 --batch-overlap` (ADR-0002): 85 batches instead of 881 sequential reroutes, 16 iterations; default `batch 1` unchanged (203 vias) |
| 2026-12-12 | 0.1 windows | **95/95** | **0 / 0** | 219 | 9 962 mm | 6.1 s | 225.5 s | `--window-margin 20 --batch 32 --batch-overlap`; CPU and GPU identical; mean window 82 % of the grid |
| 2026-12-12 | 0.1 connection windows | **95/95** | **0 / 0** | 221 | 10 140 mm | 6.5 s | 149.6 s | `--window-margin 20 --connection-window --window-max-margin 100 --batch 32 --batch-overlap`: 94 batches, mean PathFinder window 19 % of the grid; CPU and GPU identical |
| 2026-12-13 | 0.1 GPU sweeps | **95/95** | **0 / 0** | **203** | 9 934 mm | 6.1 s | **80.8 s** | default options; GPU routes in lockstep batches with the WGSL sweep kernel (was 248.9 s); with the window/batch preset 39.7 s, 221 vias |
| 2026-12-13 | 0.1 connections | **95/95** | **0 / 0** | 279 | 10 857 mm | 6.9 s | 34.7 s | preset + `--connections` (all 2-pin connections of a batch at once): 133 GPU calls instead of 1 556 (39 problems per call), 29 iterations; GPU now kernel-bound; default unchanged (203 vias); m68k 219 vias vs 212 |
| 2026-12-13 | 0.1 scans + dirty lines | **95/95** | **0 / 0** | **203** | 9 934 mm | 6.1 s | **38.0 s** | default options; sweep kernel: min-plus scans per line + only dirty lines relaxed; preset 21.3 s (221 vias), preset + `--connections` 20.6 s (279); identical CPU/GPU; m68k preset + connections GPU 117.6 s (was 180.7 s) |
| 2026-12-13 | 0.1 persistent GPU buffers | **95/95** | **0 / 0** | **203** | 9 934 mm | 6.1 s | **28.9 s** | default options; grow-only device buffers, one cost array per problem, init on the GPU; preset 17.3 s, preset + `--connections` 16.5 s; identical CPU/GPU; m68k preset + connections 90.0 s |
| 2026-12-13 | 0.1 45° (opt-in) | **95/95** | **0 / 0** | 216 | 9 371 mm | 17.2 s | — | `--diagonal --diagonal-cost 1 --max-iterations 80` (ADR-0003): 1 746 mm diagonal, 63 iterations; lengths down to 8 882 mm at other settings but more vias/bends; GPU refuses 45° for now; default unchanged (203 vias) |
| 2026-12-13 | 0.1 radix heap + bend cost (opt-in) | **95/95** | **0 / 0** | **203** | 9 934 mm | **3.9 s** | — | default options: radix heap in CPU A*, identical routes (was 6.1 s; m68k 31.6 → 19.3 s). `--bend-cost 1` (ADR-0004): 177 vias, 10 064 mm, 1 533 bends (Freerouting 2 144), score 1.002, 7.8 s — but neighbouring costs give 189–233 vias: via counts are noisy; GPU refuses bend cost |
| 2026-12-14 | 0.1 restarts | **95/95** | **0 / 0** | **188** | 9 984 mm | 11.8 s | — | `--attempts 10` (10 threads): best of seeded net orders ± bend cost by `quality::best`; score 1.026 vs Freerouting (vias 0.969, length 1.083); default (1 attempt) unchanged, 203 vias in 3.9 s; m68k 10 attempts: default order already best (191 vias), 70 s |
| 2026-12-14 | 0.1 octilinear post-pass | **95/95** | **0 / 0** | 203 | **9 340 mm** | 4.0 s | 30.8 s | default options (ADR-0005): 45° chamfers + staircases → diagonals, 1 404 bends (Freerouting 2 144), score 1.030; CPU = GPU. `--attempts 10`: **188 vias, 9 358 mm, score 0.992**, 11.9 s; m68k 26 664 mm (was 27 965), 191 vias |
| 2026-12-14 | 0.1 length clean-up + via-cost spread | **95/95** | **0 / 0** | 199 | 9 359 mm | 3.9 s | 30.2 s | default: clean-up also takes shorter paths (score 1.020); CPU = GPU. `-a 10`: **182 vias, 9 441 mm, score 0.981**, 14.4 s; `-a 20`: 181 vias, 9 286 mm, 0.970, 29 s; m68k `-a 10`: 183 vias, 26 147 mm, 79 s |
| 2026-12-14 | 0.1 parallel batches | **95/95** | **0 / 0** | 213 | 9 371 mm | **2.2 s** | 34.4 s | default now batch 16 + overlap on all cores (ADR-0006), `auto` = CPU; seed 0 is a weak draw, mean over 8 seeds 199.6 vias / 9 377 mm (one net at a time: 196.8 / 9 361). `-a 10`: **181 vias, 9 203 mm, score 0.966**, 14.9 s. m68k default 9.3 s (was 19.6), `-a 10` **162 vias**, 26 446 mm |
| 2026-12-14 | 0.1 manufacturability | **95/95** | **0 / 0 / 0 err / 0 warn** | 220 | 9 571 mm | 2.3 s | 35.3 s | DRC now also checks edge (0.3 mm), via drills/rings, stubs, weak joins, acute angles, useless vias (ADR-0007). Before: z80 5 warnings (doubled segments, 45° T-joints), m68k 2 errors (track 0.2 mm from the edge, two same-net vias 0.2 mm apart) + 12 warnings; Freerouting z80 passes all. Now 0 / 0 on every run of a 20-attempt z80 and 10-attempt m68k sweep. `-a 10`: 181 vias, 9 203 mm (unchanged); m68k default 215 vias, 26 431 mm, 9.4 s, `-a 10` 177 vias (was 162: less room at the edge) |
| 2026-12-15 | 0.1 keep-outs + existing copper | **95/95** | **0 / 0 / 0 err / 0 warn** | 220 | 9 571 mm | 2.3 s | — | ADR-0008; identical output on both boards (neither has keep-outs or copper): `-a 10` 181 vias, 9 203 mm; m68k 215 vias, `-a 10` 177. GPU not re-timed |
| 2026-12-15 | 0.1 `engine.rs` split into modules | **95/95** | **0 / 0 / 0 err / 0 warn** | 220 | 9 571 mm | 2.4 s | — | refactoring only: byte-identical output on z80 and m68k, same speed (one thread, CPU time: 4.4 s before and after). GPU checked on the demo board only |
| 2026-12-15 | 0.1 fine-pitch escapes | **95/95** | **0 / 0 / 0 err / 0 warn** | 220 | 9 571 mm | 2.3 s | — | byte-identical on z80 and m68k (no sealed pads); ADR-0009. Third-party DAC2020 bm01 (TQFP, 0.5 mm pitch): 63 → 99 / 99 nets, 160 vias, 1.2 s, `-a 10` 131 vias |
| 2026-12-15 | 0.1 copper planes | **95/95** | **0 / 0 / 0 err / 0 warn** | 220 | 9 571 mm | 2.3 s | — | ADR-0010; identical copper on both boards (no planes and no SMD pads in them); m68k 215 vias, 26 431 mm, 9.3 s |
| 2026-12-15 | 0.1 clearance per net class | **95/95** | **0 / 0 / 0 err / 0 warn** | 220 | 9 571 mm | 2.4 s | — | ADR-0011; byte-identical on both boards (one clearance for all nets). With `--edge-clearance-mm 0.5`: z80 220 vias, `-a 10` 177 vias, 9 244 mm; m68k 216 vias, `-a 10` 175 vias, 26 234 mm, 0 errors in KiCad |
| 2026-12-15 | 0.1 incomplete boards | **95/95** | **0 / 0 / 0 err / 0 warn** | 220 | 9 571 mm | 2.4 s | — | ADR-0012; byte-identical on both boards (m68k 9.4 s): they converge before the new bound matters. Third-party boards: open connections 1 731 → 384 (dev), 1 940 → 821 (holdout) |
| 2026-12-15 | 0.1 nets push each other aside | **95/95** | **0 / 0 / 0 err / 0 warn** | 196 | 9 506 mm | 3.9 s | 47.2 s | ADR-0013; mean over 7 seeds 173 vias (was 216). `-a 10`: **154 vias, 9 311 mm, score 0.902**, 24.0 s. m68k default 151 vias, 26 508 mm, 14.4 s; `-a 10` 146 vias, 26 611 mm, 118 s. CPU = GPU. Third-party boards: −5…−11 % vias, none worse |
| 2026-12-15 | 0.1 ways out around corners | **95/95** | **0 / 0 / 0 err / 0 warn** | 196 | 9 506 mm | 4.0 s | — | ADR-0014; mean over 7 seeds 176 vias (was 173). `-a 10`: 154 vias, 9 311 mm, 25.5 s. m68k default 151 vias, 26 508 mm, 14.2 s; `-a 10` 146 vias, 26 611 mm, 119 s. Third-party boards: open connections 353 → 325 (dev), 725 → 662 (holdout) |
| 2026-12-15 | 0.1 continued searches | **95/95** | **0 / 0 / 0 err / 0 warn** | 196 | 9 506 mm | 3.1 s | — | ADR-0015; byte-identical to the row above on z80, only faster. `-a 10` 16.9 s; m68k 10.5 s, `-a 10` 79 s. Third-party boards: same results, 30–40 % less time |
| 2026-12-15 | 0.1 full zones as planes | **95/95** | **0 / 0 / 0 err / 0 warn** | 196 | 9 506 mm | 3.1 s | — | ADR-0017; byte-identical on z80 and m68k (no zones), time not measured again. Third-party boards: same open connections, +0.2…3 % vias |
| 2026-12-15 | 0.1 grid start fitted to pin gaps | **95/95** | **0 / 0 / 0 err / 0 warn** | 196 | 9 506 mm | 3.1 s | — | ADR-0018; z80 unchanged (no shift). m68k default 172 vias, 26 855 mm, 12.6 s (mean of 4 seeds 159 → 168 vias); `-a 10` 150 vias, 26 272 mm, 69 s. CPU = GPU on bm05. Third-party boards: open connections 324 → 321 (dev), 712 → 701 (holdout) |
| 2026-12-16 | 0.1 via size per net class | **95/95** | **0 / 0 / 0 err / 0 warn** | 196 | 9 506 mm | 3.1 s | — | ADR-0011; byte-identical on z80 and m68k (one via for all nets), time not measured again. Other boards in KiCad: Rosco_Hat_RAM 2–6 hole errors → 0, elsoff 176 ring and hole errors → 0 |
| 2026-12-16 | 0.1 cut-outs keep the edge clearance | **95/95** | **0 / 0 / 0 err / 0 warn** | 196 | 9 506 mm | 3.1 s | — | byte-identical on z80 and m68k (no cut-outs), time not measured again. solderdemon_6502-badge in KiCad: 3 edge errors → 0 |
| 2026-12-16 | 0.1 spokes counted as KiCad does | **95/95** | **0 / 0 / 0 err / 0 warn** | 196 | 9 506 mm | 3.1 s | — | byte-identical on z80 and m68k (no pours), time not measured again. z80 with its pours in KiCad, 3 seeds: 9 starved thermals → 2 |
| 2026-12-17 | 0.1 more kinds of moves | **95/95** | **0 / 0 / 0 err / 0 warn** | 127 | 9 516 mm | 12.7 s | — | ADR-0013, update; mean over 3 seeds 176 → 124 vias. `-a 10`: **116 vias, 9 553 mm**, 104 s. m68k default 103 vias, 27 007 mm, 58 s. Third-party boards: −11 % (dev) and −14 % (holdout) vias, open connections not worse, about 3× the time |
| 2026-12-17 | 0.1 tighter bounds for big nets | **95/95** | **0 / 0 / 0 err / 0 warn** | 127 | 9 516 mm | 12.9 s | — | byte-identical on z80, m68k, the handheld and 18 third-party boards. m68k 58 → 45 s |
| 2026-12-18 | 0.1 the clean-up keeps the planes whole | **95/95** | **0 / 0 / 0 err / 0 warn** | 127 | 9 516 mm | 12.9 s | — | byte-identical on z80 (no planes). Issue732-CM5: 218 → 186 vias |
| 2026-12-18 | 0.1 stitches come last | **95/95** | **0 / 0 / 0 err / 0 warn** | 127 | 9 516 mm | 12.9 s | — | byte-identical on z80 and m68k (no pours), time not measured again. 18 boards with their pours in KiCad, 3 seeds: 2773 → 2524 vias |
| 2026-12-18 | 0.1 slack falls slowly | **95/95** | **0 / 0 / 0 err / 0 warn** | 129 | 9 639 mm | 20.3 s | — | ADR-0013, update; mean over 6 seeds 129 → 120 vias. m68k default 91 vias, 27 037 mm, 59.9 s; mean over 3 seeds 103 → 94. 18 boards in KiCad: 1681 → 1556 vias |
| 2026-12-18 | 0.1 distance bound with SIMD | **95/95** | **0 / 0 / 0 err / 0 warn** | 129 | 9 639 mm | 17.7 s | — | byte-identical on z80, m68k and 18 KiCad boards. m68k 59 → 54 s |
| 2026-12-19 | 0.1 negotiate again | **95/95** | **0 / 0 / 0 err / 0 warn** | 129 | 9 639 mm | 17.2 s | — | ADR-0012, update; z80 and m68k (91 vias, 27 037 mm, 48 s) converge, so nothing changes. Issue289 FHT-8086, 2 seeds: 71 and 77 → 57 open connections |
| 2026-12-19 | 0.1 no clean-up rounds for nothing | **95/95** | **0 / 0 / 0 err / 0 warn** | 129 | 9 639 mm | 17.0 s | — | ADR-0013, update; z80 and m68k (91 vias, 27 037 mm, 50 s) as before, as they gain in every round |
| 2026-12-19 | 0.1 bound across layers | **95/95** | **0 / 0 / 0 err / 0 warn** | 129 | 9 639 mm | 16.8 s | — | ADR-0015, update; byte-identical on z80, m68k (47 s) and 34 boards. m68k with planes inside 156 → 111 s |
| 2026-12-19 | 0.1 pad drills, exact pad entry | **95/95** | **0 / 0 / 0 err / 32 warn** | 129 | 9 639 mm | 17.6 s | — | ADR-0007, update; same routes as the version before (17.1 s in the same session). All warnings are `PadEntry`, 16 with the old test. m68k the same, 42 → 73 |
| 2026-12-19 | 0.1 clean pad entries in `smooth` | **95/95** | **0 / 0 / 0 err / 0 warn** | 129 | **9 599 mm** | 17.3 s | — | `smooth` unfixes degree-2 rim bends, guards `PadEntry`, slides 135° rim bends, and merges collinear segments inside pads: z80 32 → **0** `PadEntry` (8 splits); m68k 91 vias, 26 994 mm, 73 → **5** `PadEntry` (6 splits), 55.1 s |
| 2026-12-20 | 0.1 bounded GPU sweeps + delta slots + GPU trace | **95/95** | **0 / 0 / 0 err / 0 warn** | **129** | **9 599 mm** | 18.2 s | 151.9 s (**16.2 s** `--push-passes 0`, **8.7 s** window preset) | `WindowBound` interval-trimmed GPU sweeps, `walk_line_serial`, `prep.wgsl` sparse deltas + incremental VRAM slot patching, fused `trace.wgsl` backtrace, and lockstep `cleanup`/`pushing`: exact CPU=GPU parity (129 vias, score 0.853); `--push-passes 0` GPU **38.1 → 16.2 s** (2.35×), window preset **18.3 → 8.7 s** (2.1×) |
| 2026-12-22 | 0.1 vias and T-junctions slide | **95/95** | **0 / 0 / 0 err / 0 warn** | **129** | **9 450 mm** | not measured alone | — | ADR-0005, update; same routes, shorter copper. m68k 91 vias, 26 994 → 26 842 mm, 5 warnings as before |
| 2026-12-22 | 0.1 a via costs 100 in the clean-up | **95/95** | **0 / 0 / 0 err / 0 warn** | 130 | **9 196 mm** | not measured alone | — | ADR-0013, update; mean over 3 seeds 120 → 138 vias, 9 519 → 9 169 mm. m68k 155 vias, 26 082 mm; mean over 2 seeds 90 → 153 vias, 26 763 → 26 015 mm |
| 2026-12-25 | 0.1 release, 4 threads | **95/95** | **0 / 0 / 0 err / 0 warn** | 130 | **9 196 mm** | 9.6 s | — | ADR-0023, ADR-0024; same routes as before. m68k 155 vias, 26 082 mm, 56.4 s |
| 2026-12-28 | after 0.2.1: faster GPU sweeps, `--push-passes 0` | **95/95** | **0 / 0 / 0 err / 0 warn** | 222 | **9 170 mm** | 1.7 s | **11.1 s** | was 15.5 s on the GPU; same copper as the CPU. More vias than above because the pushing passes are off. m68k: 252 vias, 25 786 mm, CPU 6.9 s, GPU 40.6 s |
| 2026-12-28 | second route where zones are cut up anyway, 5 threads | **95/95** | **0 / 0 / 0 err / 0 warn** | 130 | **9 196 mm** | 9.5 s | — | ADR-0017; no such zones here, same routes as before. m68k 155 vias, 26 082 mm, 56.5 s |

m68k-030-cpu (4 layers), CPU: PathFinder 139/139 nets, 478 vias, 26 567 mm, 341 s (DRC not
measured); DRC-clean version **139/139, 0 violations, 0 unconnected**, 405 vias, 26 618 mm,
13 iterations, 287.7 s; with CPU A* the same result in **13.8 s**; with preferred direction
and via clean-up **191 vias**, 27 965 mm, DRC 0/0, 31.6 s. Batched (`--batch 32 --batch-overlap`):
81 batches instead of 1 189 reroutes, 213 vias, 28 074 mm, DRC 0/0, 34.0 s on CPU. No Freerouting baseline yet for
this board.

"DRC" is Sigil's built-in check on the real copper shapes (`sigil drc`), validated on
Freerouting's z80 result (0 / 0, as in KiCad). Since 2026-12-14 it also reports
manufacturing issues (errors: edge clearance, via drill spacing and rings, dangling
tracks, weak connections; warnings: acute angles, useless vias — ADR-0007). An import into KiCad is still a manual check.

`bench --reference` also prints a `quality` block: via, length and bend ratios to the
reference and a `score` (mean of the via and length ratios; 1.0 = as good as Freerouting,
none if DRC is not clean). `--strict` exits 1 if DRC is not clean or a ratio is over its
limit (`--max-vias-ratio`, `--max-length-ratio`, default 1.1 — the target below).
On 2026-12-12 z80 scores **1.062** (vias 1.046, length 1.077, bends 1.072): passes.

```bash
cargo run --release -p sigil-cli -- bench examples/boards/solderdemon/z80.dsn -b cpu \
  --reference examples/boards/solderdemon/z80.freerouting.ses --strict
cargo run --release -p sigil-cli -- route examples/boards/solderdemon/z80.dsn -b cpu
cargo run --release -p sigil-cli -- info examples/boards/solderdemon/z80.dsn --ses examples/boards/solderdemon/z80.freerouting.ses
```

**Target for Sigil:** z80 at 0 unconnected / 0 DRC in **≤ 10 s** (≥ 20× faster), with
via count and length no worse than ~10% of the baseline.
