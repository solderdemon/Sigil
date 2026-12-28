# SolderDemon reference boards

Real boards from the SolderDemon hardware projects, open hardware under the [CERN Open Hardware Licence v1.2](LICENCE.hardware.txt), not under the licence of Sigil:

- `m68k-030-cpu`: © 2026 SolderDemon. The logic and the schematic of the CPU part come from rosco_m68k Classic 030, © 2019 Ross Bamford, The Really Old-School
  Company Limited and contributors ([rosco-m68k/rosco_m68k](https://github.com/rosco-m68k/rosco_m68k)). SolderDemon changed the design and laid out a new board in 2026.
- `z80`: © 2026 SolderDemon. The DUART, the UART header and the SD wiring derive from rosco_6502 by Ross Bamford and contributors.

Both are Specctra DSN files exported from KiCad 10, which is exactly what Freerouting receives. Sigil has to route them completely and without an error after
every change of the router.

| File | Board | Layers | Nets | Pads |
|---|---|--:|--:|--:|
| `z80.dsn` | SolderDemon Z80 Mainboard r1 | 2 | 114 | 434 |
| `m68k-030-cpu.dsn` | SolderDemon m68k 030 CPU (MC68030, 32-bit SRAM) | 4 | 181 | 858 |

Rules in both: track 0.2 mm, clearance 0.2 mm (0.05 mm between SMD pads), via 0.6 / 0.3 mm.

## Results

`z80.dsn`, on an Apple M5:

| Router | Time | Open | Errors | Vias | Length |
|---|--:|--:|--:|--:|--:|
| **Sigil**, 5 threads | **9.5 s** | 0 | 0 | **130** | **9 196 mm** |
| Freerouting 2.4.1, `-mp 40` | 210.8 s | 0 | 0 | 194 | 9 220 mm |
| Freerouting 2.4.1, `-mp 20 via_costs=30` | 163.2 s | 2 | 2 | 182 | 8 987 mm |

`z80.freerouting.ses` is the second row. `m68k-030-cpu.dsn` takes Sigil 56.5 s: complete, no errors, 155 vias, 26 082 mm. There is no result of
Freerouting for it.

How Sigil got there on `z80.dsn`:

| Date | Step | Connected nets | Vias | Length | Time |
|---|---|--:|--:|--:|--:|
| 2026-12-12 | One net after the other | 68 / 95 | 157 | 5 033 mm | 2.4 s |
| 2026-12-12 | Negotiation (PathFinder), free of errors | 95 / 95 | 370 | 9 736 mm | 32.4 s |
| 2026-12-12 | A* instead of Dijkstra | 95 / 95 | 370 | 9 736 mm | 3.5 s |
| 2026-12-12 | Clean-up of vias, a preferred direction for each layer | 95 / 95 | 203 | 9 934 mm | 6.0 s |
| 2026-12-14 | 45° corners ([ADR-0005](../../../docs/adr/0005-octilinear-post-pass.md)) | 95 / 95 | 203 | 9 340 mm | 4.0 s |
| 2026-12-17 | Nets push each other aside ([ADR-0013](../../../docs/adr/0013-pushing-nets-aside.md)) | 95 / 95 | 127 | 9 516 mm | 12.7 s |
| 2026-12-25 | Version 0.1: vias slide, shorter tracks count for more | 95 / 95 | 130 | 9 196 mm | 9.6 s |

## Run them

```bash
cargo run --release -p sigil-cli -- route examples/boards/solderdemon/z80.dsn

# timings, DRC and quality next to Freerouting's result; fails if Sigil is more than 10 % worse
cargo run --release -p sigil-cli -- bench examples/boards/solderdemon/z80.dsn \
  --reference examples/boards/solderdemon/z80.freerouting.ses --strict
```

In the output of `bench`, `score` is the mean of the via and length ratios to the reference: below 1 is better than Freerouting.
