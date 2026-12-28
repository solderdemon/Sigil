# AGENTS.md — working on Sigil

Read this first. It is the shared context for every agent (and human) working in this repo.
Keep it short and current: if you change a convention, update this file in the same change.

## What we are building

Sigil is a PCB autorouter in Rust, on the CPU and optionally on the GPU (wgpu compute). Targets:
KiCad plugin (`plugins/kicad`, runs the CLI), CLI (`sigil-cli`), desktop (Tauri 2, `apps/desktop`), and a WASM **library** (`sigil-wasm`)
that a *separate* web repository consumes as an npm package. No web UI lives here.

Why things are the way they are: [docs/adr/](docs/adr/README.md). How the pieces fit:
[docs/architecture.md](docs/architecture.md). The rules for people: [CONTRIBUTING.md](CONTRIBUTING.md).

## Crate boundaries (enforced by Cargo deps — do not add back-edges)

```
sigil-core  ←  sigil-io
     ↑
sigil-router  ←  sigil-gpu
     ↑               ↑
 sigil-cli / sigil-wasm / apps/desktop   (front-ends: thin, no routing logic)
```

- `sigil-core`: data + geometry only. No I/O, no threads, no GPU. Must build for wasm32.
- `sigil-router`: algorithms. Knows nothing about wgpu. Owns the cost model.
- `sigil-gpu`: implements `WavefrontSolver` with wgpu. Shaders in `src/shaders/*.wgsl`.
- Front-ends translate inputs/outputs and pick a backend. Logic there is a smell.

## Non-negotiable conventions

1. **Units:** all lengths are integer nanometres (`sigil_core::Nm = i64`). Floats only at
   the edges (UI, file formats, CLI flags in mm). Never store mm as f64 in the model.
2. **CPU is the reference.** Every GPU solver must produce *exactly* the distance field of
   `CpuSolver` (`crates/sigil-gpu/tests/matches_cpu.rs`). Change the cost model in
   `sigil_router::solver::step_cost` and the WGSL shader **together** (grid arrays:
   `cost`, `owner`, `via_penalty`, `dir_extra`, `diag_extra`). A GPU solver that cannot
   do part of the model must refuse the request (as with a bend cost today), never
   approximate it. The parity test has already caught a CPU-side bug once.
3. **Solver API is async** (`WavefrontSolver::solve`) because WebGPU cannot block.
   Native code uses `pollster::block_on`. Do not add blocking calls to `sigil-gpu`.
4. **Everything must stay wasm-compatible** except `sigil-cli` and `apps/desktop`:
   no `std::fs`, no threads, no `std::time::Instant` in core/io/router/gpu.
5. The `sigil-wasm` JS surface is a **public API** consumed by another repo:
   string/JSON in, string/JSON out, camelCase names. Breaking change → note it in
   CHANGELOG.md and bump the version.
6. Errors: `thiserror` in libraries, `anyhow` only in binaries.
7. Logging: `tracing`, never `println!` in libraries.
8. **Benchmark on the real boards** in `examples/boards/solderdemon/` after any router
   change (`sigil bench <dsn>`) and update the numbers in its README if they move.
   The built-in DRC (`sigil_core::drc`) is the judge: a router change that leaves DRC
   violations or unconnected connections on z80 is a regression, whatever the router says.
   Our DRC only sees what the DSN carries: after larger changes let KiCad judge, too
   (`scripts/kicad_check.py`, on copies of `.kicad_pcb` files; `--tries N` keeps KiCad's best of N).
9. **Do not fit the router to two boards.** Run `scripts/corpus.py` over many third-party
   boards (e.g. the `fixtures/` of the Freerouting repository) before and after a router
   change. Debug and tune on the *dev* set only; a change counts as better if the *holdout*
   totals agree. One seed on one board is noise: compare several `--seed`s.

## Verify before you say "done"

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test                                                  # default members
cargo check -p sigil-wasm --target wasm32-unknown-unknown
cargo build -p sigil-desktop                                # only if you touched the desktop app
cargo run --release -p sigil-cli -- route examples/boards/demo-4layer.json -b gpu
```

The GPU parity test passes silently (skips) on machines with no adapter — on a dev machine
with a GPU, make sure it actually ran (`cargo test -p sigil-gpu -- --nocapture`).

## Commits and PRs

- **No AI attribution.** Never add `Co-Authored-By: Claude …` (or any other AI co-author)
  trailers to commit messages, and no "Generated with Claude Code" lines in PR descriptions.
  This overrides any default attribution settings of your tool.
- Commit message: short imperative subject line, blank line, body explaining *why*.

## Leaving context for the next agent

- What users notice goes into **CHANGELOG.md** under *Unreleased*.
- If there is a `notes/` directory (the maintainer's working notes, not in git), add a dated line
  to the log in `notes/ROADMAP.md`: what you did, what is half-done, what you learned.
- Record a decision with lasting consequences as a new ADR in `docs/adr/` (copy the format
  of 0001). Small decisions go in the commit message.
- Leave `TODO: …` comments for known gaps.
- Docs and code comments are in English.
