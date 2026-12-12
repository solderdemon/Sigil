# Changelog

Notable changes, especially to the public `sigil-wasm` JS API and the Sigil JSON format.

## [Unreleased]

### Added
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
