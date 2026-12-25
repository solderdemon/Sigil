<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/sigil-dark.svg">
    <img src="assets/brand/sigil.svg" width="112" alt="Sigil logo">
  </picture>
</p>

<h1 align="center">Sigil</h1>

<p align="center">
  <b>GPU-accelerated PCB autorouter, written in Rust.</b><br>
  One engine for the command line, the desktop and the browser.
</p>

<p align="center">
  <a href="https://github.com/solderdemon/Sigil/actions/workflows/ci.yml"><img src="https://github.com/solderdemon/Sigil/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/rust-1.87%2B-orange?logo=rust" alt="Rust 1.87+">
  <img src="https://img.shields.io/badge/GPU-wgpu%20%7C%20WebGPU-6f42c1" alt="wgpu / WebGPU">
  <img src="https://img.shields.io/badge/status-0.1-blue" alt="version 0.1">
  <img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue" alt="MIT OR Apache-2.0">
</p>

---

Sigil routes multi-layer printed circuit boards and runs its hot loop — wavefront expansion
over a 3-D routing grid — on the GPU through [wgpu](https://wgpu.rs) compute shaders
(Metal, Vulkan, DX12, WebGPU). An exact CPU reference solver sits alongside it: every GPU
result must match the CPU distance field bit for bit.

It reads Specctra **DSN** (what KiCad exports for Freerouting) and writes a Specctra
**SES** session that KiCad imports as-is, so it drops into an existing Freerouting flow.

## Highlights

- **Negotiated congestion (PathFinder)** with rip-up & reroute, via and length clean-up passes
- **Built-in DRC** on the real copper shapes — the judge of every router change
- **45° copper** through an octilinear post-pass; opt-in 45° search steps and bend cost
- **Parallel PathFinder batches** on all CPU cores, with output independent of the thread count
- **Batched GPU search**: many connections per dispatch, persistent device buffers
- **Restarts** with seeded net orders (`--attempts N`), the best result picked by a quality score
- **Lengths in integer nanometres** throughout the model — no floating-point drift

## Results

Sixteen open-hardware boards by other people, stripped of their tracks and routed again. **Sigil 0.1 / Freerouting 2.6.0**, one run each, up to
4 threads, limit 120 s, Apple M5. KiCad 10 counts the open connections and the errors on the finished board; errors that the board
has without any tracks are left out.

- Completely connected: **11 of 16**, Freerouting 1 of 16. Complete and without any KiCad error: 7, Freerouting 0.
- Fewer open connections on 15 boards, more on one (LibreSolar: 1 against 0).
- Median time 50 s, Freerouting 120 s (it reached the limit on 15 boards).

**Boards chosen before any router had run on them.** After the first run one round of general fixes followed; the table shows the result after it.
In the first run Sigil completed the same 3 boards and left 1, 4, 6, 62 and 101 connections open on the other five, in the order of the table.

| Board | To connect | Open | KiCad errors | Vias | Vias by hand | Time |
|---|--:|--:|--:|--:|--:|--:|
| Klipper Expander (Voron) | 86 | 0 / 6 | 0 / 3 | 13 / 30 | 92 | <1 s / 120 s |
| Lily58 Pro | 311 | 0 / 8 | 175 / 298 | 56 / 181 | 149 | 4 s / 120 s |
| pico-ice | 224 | 0 / 23 | 0 / 21 | 138 / 188 | 189 | 104 s / 120 s |
| LibreSolar MPPT 2420 HC | 267 | 1 / 0 | 0 / 19 | 89 / 110 | 282 | 120 s / 60 s |
| Watchy | 192 | 2 / 8 | 3 / 28 | 120 / 99 | 108 | 120 s / 120 s |
| Ultimate Hacking Keyboard, left | 424 | 2 / 55 | 0 / 19 | 161 / 123 | 181 | 72 s / 120 s |
| Glasgow revC3 | 499 | 56 / 128 | 0 / 11 | 395 / 324 | 416 | 121 s / 120 s |
| ULX3S | 499 | 111 / 273 | 35 / 47 | 841 / 169 | 554 | 121 s / 120 s |

**Popular boards that the fixes for 0.1 were developed on**, so expect less on yours:

| Board | To connect | Open | KiCad errors | Vias | Vias by hand | Time |
|---|--:|--:|--:|--:|--:|--:|
| RP2040 Stamp | 86 | 0 / 5 | 0 / 11 | 59 / 64 | 81 | 3 s / 120 s |
| ESP32-GATEWAY | 192 | 0 / 25 | 4 / 49 | 97 / 188 | 287 | 4 s / 120 s |
| Ferris Compact | 209 | 0 / 9 | 0 / 30 | 43 / 48 | 44 | 17 s / 120 s |
| Bitaxe Ultra | 233 | 0 / 4 | 0 / 5 | 126 / 179 | 201 | 28 s / 120 s |
| VESC BLDC4 | 206 | 0 / 20 | 2 / 20 | 132 / 133 | 187 | 16 s / 120 s |
| Corne Cherry | 450 | 0 / 76 | 0 / 170 | 299 / 287 | 452 | 140 s / 120 s |
| ESP32-EVB | 312 | 0 / 58 | 11 / 67 | 168 / 296 | 307 | 19 s / 120 s |
| HackRF One | 499 | 0 / 12 | 0 / 216 | 498 / 621 | 498 | 122 s / 120 s |

How to read this:

- Sigil also got the rules that a DSN leaves out (`--kicad-board`); Freerouting has no way to take them. Part of its errors comes from that.
- With more time Freerouting connects more. In an earlier test with 600 s it still completed none of six boards from the second table.
- Vias and lengths of incomplete boards do not compare. No board was completed by both, so there is no verdict on length here.
- On dense boards (Glasgow, ULX3S) neither router comes close to finishing in two minutes.
- Errors that remain for Sigil: vias as the board's own class defines them (Lily58, 56), openings in the solder mask that footprints bring along,
  copper drawn inside footprints without a net (jumpers, antennas), which Sigil does not see, and pads with too few thermal spokes.

On our own [Z80 mainboard](examples/boards/solderdemon/README.md) (95 nets) Sigil needs 10 s, 130 vias and 9 196 mm; the 4-layer `m68k-030-cpu`
takes 56 s. Both are complete and clean. The GPU backend (`-b gpu`) gives the same distances as the CPU but is slower for now.

Full history: [progress table](examples/boards/solderdemon/README.md#sigil-progress).

## Quick start

Ready-made command-line binaries for macOS, Windows and Linux are on the [releases page](https://github.com/solderdemon/Sigil/releases); with one of
them, `sigil` takes the place of `cargo run --release -p sigil-cli --` below. The one for Windows has no GPU backend. They are not signed: on macOS, run
`xattr -d com.apple.quarantine sigil` once after a download with the browser.

```bash
# route a KiCad/Specctra board → z80.ses next to it (KiCad: File → Import → Specctra Session)
cargo run --release -p sigil-cli -- route examples/boards/solderdemon/z80.dsn

# the same with the rules a DSN leaves out, read from the KiCad board: pad clearances, holes, solder mask
cargo run --release -p sigil-cli -- route board.dsn --kicad-board board.kicad_pcb

# compare against Freerouting's result: timings, DRC and quality metrics as JSON
cargo run --release -p sigil-cli -- bench examples/boards/solderdemon/z80.dsn \
  --reference examples/boards/solderdemon/z80.freerouting.ses

# check clearances and connectivity of any session
cargo run --release -p sigil-cli -- drc examples/boards/solderdemon/z80.dsn --ses examples/boards/solderdemon/z80.ses

# which GPU would be used
cargo run --release -p sigil-cli -- gpu-info
```

Pick the backend with `-b cpu` or `-b gpu`; `sigil --help` lists every option.

## Three front-ends, one engine

| Target | What | Where |
|---|---|---|
| CLI | `sigil route`, `drc`, `bench`, `info`, `gpu-info` | [`crates/sigil-cli`](crates/sigil-cli) |
| Desktop | Tauri 2 app with a board viewer | [`apps/desktop`](apps/desktop) |
| Web | WASM **library** (npm package, WebGPU with CPU fallback) | [`crates/sigil-wasm`](crates/sigil-wasm) |

The web build is a library only: a separate repository embeds the package in a web page.

<details>
<summary>Desktop app and WASM build</summary>

Desktop (needs the Tauri CLI once: `cargo install tauri-cli --version "^2"`):

```bash
cd apps/desktop/src-tauri && cargo tauri dev
```

WASM package (needs `cargo install wasm-pack`):

```bash
scripts/build-wasm.sh          # → crates/sigil-wasm/pkg
```

```js
import init, { routeJson } from "@sigil/sigil-wasm";
await init();
const routed = await routeJson(boardJson, JSON.stringify({ backend: "auto" }));
```

API reference: [`crates/sigil-wasm/README.md`](crates/sigil-wasm/README.md).
</details>

## Architecture

```
sigil-core  ←  sigil-io            data + geometry + DRC   ←  DSN / SES / JSON / KiCad
     ↑
sigil-router  ←  sigil-gpu         algorithms, cost model  ←  wgpu solver + WGSL shaders
     ↑               ↑
 sigil-cli / sigil-wasm / apps/desktop          thin front-ends
```

| Crate | Role |
|---|---|
| `sigil-core` | Board model in integer nm, geometry, design rules, DRC, quality metrics |
| `sigil-io` | Specctra DSN in / SES out, Sigil JSON, S-expression parser |
| `sigil-router` | Routing grid, `WavefrontSolver` trait, CPU A* reference, PathFinder engine, post-passes |
| `sigil-gpu` | `WavefrontSolver` on wgpu: wavefront and batched sweep kernels |

Details: [docs/architecture.md](docs/architecture.md) · design decisions in [docs/adr](docs/adr/).

## Roadmap

The north star: route the Z80 board to 0 unconnected / 0 DRC in **≤ 10 s** with vias and
length within ~10 % of Freerouting — then the 4-layer board. Live task list and log:
[ROADMAP.md](ROADMAP.md).

## Contributing

Read [AGENTS.md](AGENTS.md) first — conventions for humans and AI agents alike. Before a PR:

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test
cargo check -p sigil-wasm --target wasm32-unknown-unknown
```

Router changes come with a benchmark row on the real boards
([`examples/boards/solderdemon`](examples/boards/solderdemon/README.md)).

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT),
at your option. Unless you state otherwise, any contribution you submit is dual-licensed
the same way, without additional terms.

Reference boards in `examples/boards/solderdemon` are open hardware (MIT / CERN-OHL v1.2).
