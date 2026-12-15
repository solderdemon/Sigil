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
  <img src="https://img.shields.io/badge/status-pre--alpha-yellow" alt="pre-alpha">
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

Benchmark: the real 2-layer [SolderDemon Z80 mainboard](examples/boards/solderdemon/README.md)
(95 nets, 434 pads), Apple M5. "DRC" is Sigil's own check, validated against KiCad.

| Router | Unconnected | DRC | Vias | Length | Time |
|---|:-:|:-:|--:|--:|--:|
| Freerouting 2.4.1 (`-mp 40`) | 0 | 0 | 194 | 9 220 mm | 210.8 s |
| **Sigil**, CPU, default | 0 | 0 | 196 | 9 506 mm | **3.9 s** |
| **Sigil**, CPU, `--attempts 10` | 0 | 0 | **154** | 9 311 mm | 24.0 s |

With 10 attempts Sigil needs 21 % fewer vias than Freerouting for 1 % more length (quality
score 0.902, where 1.0 = as good as Freerouting, lower is better). The default run uses all CPU cores; the GPU backend
(`-b gpu`) takes 47.2 s for now. The 4-layer `m68k-030-cpu` board routes completely too
(139/139 nets, DRC clean) in 14.4 s.

Full history: [progress table](examples/boards/solderdemon/README.md#sigil-progress).

## Quick start

```bash
# route a KiCad/Specctra board → z80.ses next to it (KiCad: File → Import → Specctra Session)
cargo run --release -p sigil-cli -- route examples/boards/solderdemon/z80.dsn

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
