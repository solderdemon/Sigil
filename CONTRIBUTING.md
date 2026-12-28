# Contributing to Sigil

## Report a problem

A board that comes out badly helps more than anything else. [Open an issue](https://github.com/solderdemon/Sigil/issues/new/choose) with the KiCad version,
your system and, if you can share it, the board (`.kicad_pcb` and `.kicad_pro` in a zip).

## Build and test

You need [Rust](https://rustup.rs); the right version is picked by `rust-toolchain.toml`.

```bash
cargo build --release -p sigil-cli
cargo run --release -p sigil-cli -- route examples/boards/solderdemon/z80.dsn
```

Before you send a change:

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test
cargo check -p sigil-wasm --target wasm32-unknown-unknown
```

The tests of the GPU solver skip themselves without a word where there is no GPU. `cargo test -p sigil-gpu -- --nocapture` shows whether they ran.

### Other parts

| Part | How to build it |
|---|---|
| KiCad plugin | [Build the package](docs/kicad-plugin.md#build-the-package). `SIGIL_BIN` makes an installed plugin use another `sigil` |
| Desktop app | Once `cargo install tauri-cli --version "^2"`, then `cd apps/desktop/src-tauri && cargo tauri dev` |
| WASM library | Once `cargo install wasm-pack`, then `scripts/build-wasm.sh` → `crates/sigil-wasm/pkg` |

## How the code is laid out

```
sigil-core  ←  sigil-io            data, geometry, DRC     ←  DSN / SES / JSON / KiCad
     ↑
sigil-router  ←  sigil-gpu         algorithms, cost model  ←  wgpu solver, WGSL shaders
     ↑               ↑
 sigil-cli / sigil-wasm / apps/desktop          thin front-ends
```

[Architecture](docs/architecture.md) explains the router, the [design decisions](docs/adr/README.md) why it is that way.

## Rules that keep it working

- **Lengths are integer nanometres** (`sigil_core::Nm`). Floats only at the edges: files, flags, UI.
- **The CPU is the reference.** The GPU gives exactly the same distances or refuses the request. A change of the cost model goes into
  `sigil_router::solver::step_cost` and the shaders together.
- **Core, io, router and gpu stay WASM-compatible**: no files, threads or clocks in them.
- **`sigil-wasm` is a public API.** Breaking changes go into the [changelog](CHANGELOG.md).
- Errors with `thiserror` in libraries, `anyhow` in binaries only. Logs with `tracing`.

## Changes to the router

A change that helps one board often hurts another, so measure:

1. `sigil bench` on both [reference boards](examples/boards/solderdemon/README.md). They have to stay complete and clean.
2. `scripts/corpus.py` over many third-party boards, before and after, for example the `fixtures/` of the Freerouting repository. Look at and tune on the
   *dev* half only. The change counts if the totals of the *holdout* half agree.
3. More than one `--seed`: a single run is noise.
4. `scripts/kicad_check.py` after larger changes. KiCad sees what our own checker does not.

Say in the commit message what you measured. A decision with lasting consequences gets a record in [`docs/adr`](docs/adr/README.md).

## Commits

A short imperative subject line, a blank line, then *why*. Documentation and comments are in English. Contributions are licensed under MIT OR Apache-2.0,
like the rest.
