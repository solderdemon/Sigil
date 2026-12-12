# Changelog

Notable changes, especially to the public `sigil-wasm` JS API and the Sigil JSON format.

## [Unreleased]

### Added
- Specctra DSN import and SES export (`sigil-io::specctra`), S-expression reader.
- WASM API: `dsnToJson`, `boardToSes`.
- CLI: `.dsn` input, `.ses` output, `sigil info --ses <file>`.
- Board JSON: optional `name`, `boundary` (edge polygon), pad `name`, net `track_width` / `clearance`.
- Initial scaffold: core model, JSON I/O, CPU + GPU wavefront solvers, router, CLI, WASM
  bindings (`version`, `gpuAvailable`, `routeJson`), Tauri desktop shell.
