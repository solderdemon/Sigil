<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/sigil-dark.svg">
    <img src="assets/brand/sigil.svg" width="112" alt="Sigil logo">
  </picture>
</p>

<h1 align="center">Sigil</h1>

<p align="center">
  <b>An autorouter for KiCad: press the button, the board is routed.</b><br>
  Open source, written in Rust. Runs on your computer, nothing is uploaded.
</p>

<p align="center">
  <a href="https://github.com/solderdemon/Sigil/actions/workflows/ci.yml"><img src="https://github.com/solderdemon/Sigil/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/KiCad-10-314cb0?logo=kicad" alt="KiCad 10">
  <img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue" alt="MIT OR Apache-2.0">
</p>

![A Z80 computer before and after Sigil](assets/before-after.png)

<p align="center"><sub>Our Z80 computer, two layers: 314 connections in 17 seconds with 82 vias, and KiCad's design rules checker finds no error.
The copper pours are hidden here.</sub></p>

## Install

1. Download `sigil-kicad-plugin.zip` from the [releases page](https://github.com/solderdemon/Sigil/releases). Do not unpack it.
2. In KiCad's main window: **Plugin and Content Manager → Install from File…**, and pick the file.
3. Open a board in the PCB editor and press the Sigil button in the toolbar (or **Tools → External Plugins → Route with Sigil**).

Sigil takes the clearances, net classes and holes from your project and leaves the tracks alone that are there already: lay the critical ones by hand first. You see the
progress, can stop at any time and keep what is done, and one **Undo** takes it all back. Then run the design rules checker, as with any router.

To route only a part of the board, select footprints, pads or tracks before you press the button: Sigil then offers to route only the connections that end there. Do that for what has to come first; the rest of a dense board is better routed in one go.

Tested with KiCad 10 on macOS. The package also has binaries for Windows and Linux and should work from KiCad 8 on, but nobody has tried that yet:
please [tell us](https://github.com/solderdemon/Sigil/issues).

What the plugin does not do yet:

- It does not read custom rules (`.kicad_dru`). The design rules checker does, so it shows where they are broken.
- It routes differential pairs like any two nets: lay them by hand first. No length matching, no blind or buried vias.
- It does not move tracks that are there. After a selection it may not find a way for all of the rest, which it would have found for the whole board at once.

## Results

Sixteen open-hardware boards by other people, stripped of their tracks and routed again. **Sigil / Freerouting 2.6.0**, one run each,
limit 120 s, Apple M5. Sigil ran as the plugin does, with all but one of the cores; Freerouting got a DSN from KiCad and up to 4 threads. KiCad 10 counts the open
connections and the errors on the finished board; errors that the board has without any tracks are left out.

- Completely connected: **11 of 16**, Freerouting 1 of 16. Complete and without any KiCad error: 7, Freerouting 0.
- Fewer open connections on 15 boards, more on one (LibreSolar: 1 against 0).
- Median time 54 s, Freerouting 120 s (it reached the limit on 15 boards).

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

How to read this:

- Sigil was developed on these boards: the first eight were new to it before version 0.1, and in that first run it completed three of them. Expect less on yours.
- Sigil knows all rules of the board. A DSN leaves some out, and part of Freerouting's errors comes from that.
- With more time Freerouting connects more. In an earlier test with 600 s it still completed none of six boards from the second half.
- Vias of incomplete boards do not compare. No board was completed by both, so there is no verdict on length here.
- **Dense boards are not solved**: on Glasgow and ULX3S neither router comes close to finishing in two minutes.
- Errors that remain for Sigil: vias as the board's own class defines them (Lily58, 56), an antenna that is one piece of copper with ground (Watchy), openings in the
  solder mask that belong to no pad (ULX3S, HackRF) and pads with too few thermal spokes (pico-ice, 5).

On our own [Z80 mainboard](examples/boards/solderdemon/README.md) (95 nets) Sigil needs 10 s, 130 vias and 9 196 mm; the 4-layer `m68k-030-cpu`
takes 56 s. Both are complete and clean.

Full history: [progress table](examples/boards/solderdemon/README.md#sigil-progress).

## Command line

Binaries for macOS, Windows and Linux are on the [releases page](https://github.com/solderdemon/Sigil/releases); with one of
them, `sigil` takes the place of `cargo run --release -p sigil-cli --` below. The one for Windows has no GPU backend. They are not signed: on macOS, run
`xattr -d com.apple.quarantine sigil` once after a download with the browser.

```bash
# route a KiCad board: writes a routed copy, with all rules of the board and its project
cargo run --release -p sigil-cli -- route board.kicad_pcb -o routed.kicad_pcb

# route a Specctra DSN, as for Freerouting → z80.ses next to it (KiCad: File → Import → Specctra Session)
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

## How it works

- **Negotiated congestion (PathFinder)** with rip-up & reroute, then passes that remove vias and detours
- **Built-in DRC** on the real copper shapes — the judge of every router change
- **Parallel** on all CPU cores, with output independent of the thread count
- **Wavefront search on the GPU** through [wgpu](https://wgpu.rs) (Metal, Vulkan, DX12, WebGPU) as an option: the same distances as on the CPU, bit for bit, but
  slower for now
- **45° copper**, differential pairs and wider supplies by the names of the nets (`--intent auto`), restarts with seeded net orders (`--attempts N`)
- **Lengths in integer nanometres** throughout the model — no floating-point drift

## One engine, four front-ends

| Target | What | Where |
|---|---|---|
| KiCad | Plugin with a button in the PCB editor | [`plugins/kicad`](plugins/kicad) |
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

Next: dense boards, routing of selected nets only, and a GPU search that is faster than the CPU. Live task list and log:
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

The reference boards in `examples/boards/solderdemon` are open hardware under the CERN-OHL v1.2, in part based on work by Ross Bamford and contributors:
see [there](examples/boards/solderdemon/README.md). The licences of the libraries inside the binaries come with each download (`THIRD-PARTY-LICENSES.txt`).
