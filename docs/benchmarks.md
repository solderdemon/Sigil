# Benchmarks

Sixteen open-hardware boards by other people, stripped of their tracks and routed again by Sigil 0.2.1 and by
[Freerouting](https://github.com/freerouting/freerouting) 2.6.0. KiCad 10 is the judge.

| | Sigil 0.2.1 | Freerouting 2.6.0 |
|---|--:|--:|
| Boards completely connected | **11** of 16 | 1 of 16 |
| … and without any KiCad error | **7** | 0 |
| Fewer open connections | on **15** boards | on 1 board |
| Median time | **54 s** | 120 s (the limit) |

## All boards

Every pair of numbers is **Sigil / Freerouting**; "Vias by hand" is the original layout.

| Board | To connect | Open | KiCad errors | Vias | Vias by hand | Time |
|---|--:|--:|--:|--:|--:|--:|
| Klipper Expander (Voron) | 86 | 0 / 6 | 0 / 3 | 14 / 30 | 92 | <1 s / 120 s |
| Lily58 Pro | 317 | 0 / 8 | 57 / 298 | 56 / 181 | 149 | 4 s / 120 s |
| pico-ice | 244 | 0 / 23 | 5 / 21 | 253 / 188 | 189 | 69 s / 120 s |
| LibreSolar MPPT 2420 HC | 267 | 1 / 0 | 0 / 19 | 92 / 110 | 282 | 121 s / 60 s |
| Watchy | 192 | 2 / 8 | 3 / 28 | 113 / 99 | 108 | 120 s / 120 s |
| Ultimate Hacking Keyboard, left | 425 | 2 / 55 | 0 / 19 | 167 / 123 | 181 | 76 s / 120 s |
| Glasgow revC3 | 745 | 43 / 128 | 0 / 11 | 397 / 324 | 416 | 121 s / 120 s |
| ULX3S | 713 | 97 / 273 | 30 / 47 | 882 / 169 | 554 | 122 s / 120 s |
| RP2040 Stamp | 94 | 0 / 5 | 0 / 11 | 60 / 64 | 81 | 3 s / 120 s |
| ESP32-GATEWAY | 209 | 0 / 25 | 0 / 49 | 92 / 188 | 287 | 4 s / 120 s |
| Ferris Compact | 223 | 0 / 9 | 0 / 30 | 50 / 48 | 44 | 21 s / 120 s |
| Bitaxe Ultra | 233 | 0 / 4 | 0 / 5 | 127 / 179 | 201 | 38 s / 120 s |
| VESC BLDC4 | 215 | 0 / 20 | 1 / 20 | 127 / 133 | 187 | 20 s / 120 s |
| Corne Cherry | 453 | 0 / 76 | 0 / 170 | 306 / 287 | 452 | 133 s / 120 s |
| ESP32-EVB | 344 | 0 / 58 | 0 / 67 | 163 / 296 | 307 | 20 s / 120 s |
| HackRF One | 954 | 0 / 12 | 2 / 216 | 504 / 621 | 498 | 122 s / 120 s |

## Conditions

- One run each, with a limit of 120 s, on an Apple M5. A run can end a little after the limit.
- Sigil ran as the KiCad plugin runs it, with all but one of the cores. Freerouting got a DSN exported by KiCad and up to 4 threads.
- KiCad 10 counts the open connections and the errors on the finished board. Errors that the board has without any tracks are left out.

## How to read this

- **Sigil was developed on these boards.** The first eight were new to it before version 0.1, and in that first run it completed three of them. Expect
  less on yours.
- Sigil knows all rules of the board. A DSN leaves some out, and part of Freerouting's errors comes from that.
- With more time Freerouting connects more. In an earlier test with 600 s it still completed none of six boards from the second half.
- Vias of incomplete boards do not compare. No board was completed by both, so there is no verdict on track length here.
- **Dense boards are not solved.** On Glasgow and ULX3S neither router comes close to finishing in two minutes.
- The errors that remain for Sigil: vias as the board's own class defines them (Lily58, 56), an antenna that is one piece of copper with ground
  (Watchy), openings in the solder mask that belong to no pad (ULX3S, HackRF) and pads with too few thermal spokes (pico-ice, 5).
- These are the numbers of 0.2.1. In 0.3.0 pico-ice comes out better, with 152 vias and no KiCad errors in 80 s; the sixteen boards were not all measured again.
- One seed on one board is noise: the same router can come out ten percent better or worse with another order of the nets.

## The reference boards in this repository

Two boards of our own are in [`examples/boards/solderdemon`](../examples/boards/solderdemon/README.md), and anyone can run them:

| Board | Layers | Connected | DRC | Vias | Track length | Time |
|---|--:|--:|--:|--:|--:|--:|
| `z80.dsn` | 2 | 95 / 95 nets | clean | 130 | 9 196 mm | 10 s |
| `m68k-030-cpu.dsn` | 4 | 139 / 139 nets | clean | 155 | 26 082 mm | 56 s |

```bash
cargo run --release -p sigil-cli -- bench examples/boards/solderdemon/z80.dsn \
  --reference examples/boards/solderdemon/z80.freerouting.ses
```

## Measure it yourself

| Script | What it does |
|---|---|
| [`scripts/kicad_check.py`](../scripts/kicad_check.py) | Routes copies of `.kicad_pcb` files, with Sigil or Freerouting, and lets KiCad's design rules checker judge |
| [`scripts/compare_freerouting.py`](../scripts/compare_freerouting.py) | Routes a directory of DSN files with both routers under the same limits |
| [`scripts/corpus.py`](../scripts/corpus.py) | Runs two versions of Sigil over many boards and compares them |

Each one explains its options at the top of the file. The chart in the README is drawn from the table above by
[`scripts/results_chart.py`](../scripts/results_chart.py).
