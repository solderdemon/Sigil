# Changelog

Notable changes, especially to the public `sigil-wasm` JS API and the Sigil JSON format.

## [Unreleased]

### Added
- Geometric DRC + connectivity (`sigil_core::drc::check`): clearance on real shapes,
  unconnected connections. CLI `sigil drc <board> [--ses]`, `sigil bench <dsn>
  [--reference <ses>]` (JSON metrics), `sigil route` prints a DRC summary.
- WASM API: `drcJson(boardJson)`.
- CPU solver runs A* when `WaveRequest::min_step` > 0 (new field; Rust API), with output
  identical to the full field. z80 routes in 3.5 s (was 32 s), m68k in 13.8 s (was 288 s).
- Board JSON: pad shape `{ "round_rect": { "w", "h", "r" } }` (ovals, rounded rectangles
  from DSN). **Consumers that switch on pad shape must handle the new variant.**
- Negotiated-congestion (PathFinder) router: rip-up and reroute until no clearance conflicts
  on the grid. `RouteOptions` gained `max_iterations`, `present_factor`, `present_growth`,
  `history_factor`; `RouteResult` gained `iterations`, `conflicts`. CLI `--max-iterations`.
- Grid `via_penalty` array (cost model + WGSL shader binding 5); `WaveRequest::targets`
  enables early exit in the CPU solver.
- Specctra DSN import and SES export (`sigil-io::specctra`), S-expression reader.
- WASM API: `dsnToJson`, `boardToSes`.
- CLI: `.dsn` input, `.ses` output, `sigil info --ses <file>`.
- Board JSON: optional `name`, `boundary` (edge polygon), pad `name`, net `track_width` / `clearance`.
- Initial scaffold: core model, JSON I/O, CPU + GPU wavefront solvers, router, CLI, WASM
  bindings (`version`, `gpuAvailable`, `routeJson`), Tauri desktop shell.

### Fixed
- Router left real clearance violations the grid model did not see (z80: 89, 2 shorts):
  wide tracks and vias too close to pads, wide-vs-wide tracks, no ring around net-less
  pads, track segments cutting round pad corners between cell centres. z80 is now
  DRC-clean.
