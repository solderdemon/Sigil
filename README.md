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
  <a href="https://github.com/solderdemon/Sigil/actions/workflows/ci.yml"><img src="https://github.com/solderdemon/Sigil/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/solderdemon/Sigil/releases/latest"><img src="https://img.shields.io/github/v/release/solderdemon/Sigil?label=release" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/KiCad-10-314cb0?logo=kicad" alt="KiCad 10">
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue" alt="MIT OR Apache-2.0"></a>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#results">Results</a> ·
  <a href="#command-line">Command line</a> ·
  <a href="docs/README.md">Documentation</a> ·
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

![A Z80 computer before and after Sigil](assets/before-after.png)

<p align="center"><sub>Our Z80 computer, two layers: 314 connections in 17 seconds with 82 vias, and KiCad's design rules checker finds no error.
The copper pours are hidden here.</sub></p>

## What it does

- **Follows the rules of your project**: clearances, net classes, track widths, vias, holes and the board edge.
- **Leaves your tracks alone.** Lay the critical ones by hand, and Sigil routes the rest around them.
- **Routes all of the board, or only what you select**: footprints, pads or tracks.
- **Keeps planes whole** where it can, and connects their nets with vias.
- **Is easy to stop and to take back.** You see the progress, can keep what is done at any time, and one Undo removes it all.
- **Checks its own work** with a design rules checker on the real copper shapes.

## Install

1. Download `sigil-kicad-plugin.zip` from the [releases page](https://github.com/solderdemon/Sigil/releases). Do not unpack it.
2. In KiCad's main window: **Plugin and Content Manager → Install from File…**, and pick the file.
3. Open a board in the PCB editor and press the Sigil button in the toolbar (or **Tools → External Plugins → Route with Sigil**).

Then run the design rules checker, as with any router. More in the [guide to the plugin](docs/kicad-plugin.md).

> [!IMPORTANT]
> Sigil is young. It is tested with KiCad 10 on macOS. The package also has binaries for Windows and Linux and should work from KiCad 8 on, but nobody
> has tried that yet: please [tell us](https://github.com/solderdemon/Sigil/issues) how it goes.

## Results

Sixteen open-hardware boards by other people, stripped of their tracks and routed again, with two minutes for each and KiCad 10 as the judge:

| | Sigil 0.2.1 | Freerouting 2.6.0 |
|---|--:|--:|
| Boards completely connected | **11** of 16 | 1 of 16 |
| … and without any KiCad error | **7** | 0 |
| Median time | **54 s** | 120 s (the limit) |

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/results-dark.svg">
  <img src="assets/results.svg" alt="Connections left open on each of the sixteen boards: Sigil leaves fewer open than Freerouting on fifteen of them">
</picture>

Take this with a grain of salt: it is one run each, Sigil was developed on these boards, and Freerouting connects more when it gets more time. All
numbers, the conditions and what they do not show are in the [benchmarks](docs/benchmarks.md).

## What it does not do yet

- **Dense boards.** ULX3S still has 97 of 713 connections open after two minutes, Glasgow 43 of 745.
- **Differential pairs and length matching.** The plugin routes pairs like any two nets: lay them by hand first.
- **Custom rules** (`.kicad_dru`). The design rules checker reads them, so it shows where they are broken.
- **Blind and buried vias.**
- **Moving tracks** that are already on the board.

## Command line

Sigil also routes KiCad boards and Specctra DSN files without KiCad. Take a binary from the
[releases page](https://github.com/solderdemon/Sigil/releases), or build it with `cargo build --release -p sigil-cli`.

```bash
# a KiCad board: writes a routed copy
sigil route board.kicad_pcb -o routed.kicad_pcb

# a Specctra DSN, as for Freerouting: writes a session to import
sigil route board.dsn

# clearances and connectivity of any routed board
sigil drc routed.kicad_pcb
```

All commands and the options that matter: [command line](docs/cli.md).

## How it works

Nets first share space and then negotiate for it (PathFinder): where two of them collide the place gets more expensive, until each has found its own way.
After that Sigil removes vias and detours, pushes nets aside where this helps others, and cuts the corners to 45°. The search runs on all CPU cores, and the
result does not depend on how many there are. Lengths are integer nanometres throughout.

There is also a search on the GPU, through [wgpu](https://wgpu.rs). It gives exactly the same copper as the CPU, but is slower for now, so it is off by
default.

| Part | What it is |
|---|---|
| [`plugins/kicad`](plugins/kicad) | The plugin with the button in the PCB editor |
| [`crates/sigil-cli`](crates/sigil-cli) | The command line, which the plugin runs too |
| [`apps/desktop`](apps/desktop) | A desktop app with a board viewer (Tauri 2), an early version |
| [`crates/sigil-wasm`](crates/sigil-wasm) | A library for web pages (WebAssembly) |
| [`crates/sigil-router`](crates/sigil-router) | The router itself |
| [`crates/sigil-gpu`](crates/sigil-gpu) | The search on the GPU |
| [`crates/sigil-io`](crates/sigil-io) | KiCad, Specctra and JSON files |
| [`crates/sigil-core`](crates/sigil-core) | Board model, geometry, design rules checker |

More in [architecture](docs/architecture.md) and the [design decisions](docs/adr/README.md), with what was tried and dropped.

## Contributing

The most useful thing right now is **a board that comes out badly**, or a word on whether the plugin starts on your system:
[open an issue](https://github.com/solderdemon/Sigil/issues/new/choose). For code, start with [CONTRIBUTING.md](CONTRIBUTING.md).

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. Unless you state otherwise, any
contribution you submit is dual-licensed the same way, without additional terms.

The reference boards in `examples/boards/solderdemon` are open hardware under the CERN-OHL v1.2, in part based on work by Ross Bamford and contributors:
see [there](examples/boards/solderdemon/README.md). The licences of the libraries inside the binaries come with each download
(`THIRD-PARTY-LICENSES.txt`).
