<p align="center"><img src="assets/brand/sigil.svg" width="96" alt="Sigil"></p>

# Sigil

**GPU-accelerated PCB autorouter, written in Rust.**

Sigil routes multi-layer printed circuit boards (4+ copper layers) and does the heavy
lifting — wavefront expansion over a 3-D routing grid — on the GPU via
[wgpu](https://wgpu.rs) compute shaders (Metal, Vulkan, DX12, WebGPU), with an exact CPU
reference implementation alongside.

One engine, three ways to use it:

| Target   | What                                  | Where                          |
|----------|---------------------------------------|--------------------------------|
| CLI      | `sigil route board.dsn -o board.ses`  | `crates/sigil-cli`             |
| Desktop  | Tauri 2 app with board viewer         | `apps/desktop`                 |
| Web      | WASM **library** (npm package)        | `crates/sigil-wasm`            |

The web build is a library only: a separate repository imports the package and embeds it
in a web page. This repo contains no web UI.

> Status: **pre-alpha scaffold** (v0.1). Routes simple boards end to end on CPU and GPU with
> identical results. See [ROADMAP.md](ROADMAP.md).

## Quick start

```bash
cargo test                                  # core, io, router, gpu, cli
cargo run --release -p sigil-cli -- route examples/boards/demo-4layer.json
cargo run --release -p sigil-cli -- gpu-info
```

Desktop app (needs the Tauri CLI once: `cargo install tauri-cli --version "^2"`):

```bash
cd apps/desktop/src-tauri && cargo tauri dev
```

WASM package (needs `cargo install wasm-pack`):

```bash
scripts/build-wasm.sh          # → crates/sigil-wasm/pkg (npm package)
```

## Repository layout

```
crates/
  sigil-core     board model, geometry, design rules (pure, no deps)
  sigil-io       file formats: Sigil JSON (done), KiCad, Specctra DSN/SES (planned)
  sigil-router   routing grid, WavefrontSolver trait, CPU reference solver, router engine
  sigil-gpu      wgpu compute solver + WGSL shaders
  sigil-cli      `sigil` binary
  sigil-wasm     wasm-bindgen API → npm package
apps/desktop     Tauri 2 shell (src-tauri/) + plain HTML/JS viewer (ui/)
docs/            architecture, ADRs
examples/boards  sample boards
scripts/         helper scripts
```

More: [docs/architecture.md](docs/architecture.md) · [AGENTS.md](AGENTS.md) (conventions for
contributors and AI agents) · [ROADMAP.md](ROADMAP.md).

## License

MIT OR Apache-2.0 (to be confirmed before the first release).
