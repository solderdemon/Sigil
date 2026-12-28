# Changelog

Notable changes, especially to the public `sigil-wasm` JS API and the Sigil JSON format.

## [Unreleased]

## [0.3.0] - 2026-12-28

Routing only what is selected.

### Added
- Routing a selection (ADR-0026): with footprints, pads, groups or tracks selected, the KiCad plugin offers to route only the connections that end there. On the command line:
  `--net NAME` and `--pads FILE`; the `result` of `--remote` has `selected` with the number of connections, of those still open, and of those that the new tracks cut out of zones.

### Changed
- `sigil route -b gpu` is about 28 % faster on z80, with the same copper. The CPU is still faster and stays the default.
- Boards with zones on inner signal layers: a complete route that has faults and cuts up the zones all the same is made again with tracks allowed there,
  and the better one counts (ADR-0017). pico-ice: 152 vias instead of 253, no KiCad errors instead of 5, in 80 s instead of 69 s.
- The README is shorter, with guides in `docs/`: the KiCad plugin, the command line, the benchmarks. How to build, test and measure is in `CONTRIBUTING.md`.

## [0.2.1] - 2026-12-27

### Added
- The licences of all libraries inside the binaries come with each download and with the KiCad plugin (`THIRD-PARTY-LICENSES.txt`, collected by
  `scripts/third_party_licenses.py`).
- The reference boards in `examples/boards/solderdemon` have the text of their licence (CERN-OHL v1.2) and say whose work they are based on.

### Changed
- Boards that are too dense for all their nets: the negotiation ends when many conflicts hardly become fewer, instead of using up the time limit, so that there is time left to
  save connections (ADR-0012). In 120 s ULX3S has 97 connections open instead of 174, Glasgow 43 instead of 65. Boards with fewer than 30 nets in conflict are not affected.
- The results on the sixteen boards in the README are measured again. pico-ice came out worse, 253 vias instead of 152 and 5 pads with too few thermal spokes: it is complete at the
  first try now, and the second one, which was better, is only made for incomplete boards. With two other seeds nothing changes there.

## [0.2.0] - 2026-12-27

A button in KiCad. Results on sixteen boards: README.

### Added
- KiCad plugin (`plugins/kicad`, packed by `scripts/build_kicad_plugin.py`; ADR-0025): a button in the PCB editor that routes the open connections of the board.
- Copper drawn in a `.kicad_pcb` that is no pad (antennas, jumpers, lines and texts on copper layers, extra shapes of custom pads) is an obstacle. It comes as
  a pad without a name in the board JSON. With `--kicad-board`, a board from a DSN gets it as well.
- `.kicad_pcb`: Bézier curves on `Edge.Cuts`, several boards in one file, windows and arcs in the outlines of zones and rule areas, the copper ring around
  holes that are not plated.
- `sigil route --remote`: progress and result as lines of JSON on stdout; a line on stdin, or its end, stops the route.
- `--kicad-board` also takes the clearance to the board edge, that of the pours and their thermal gap.

### Changed
- A rule area with a window in it blocked the window, too: such boards were not routed at all from a `.kicad_pcb`.
- Arcs and circles from a `.kicad_pcb` are followed to within half a micrometre where that takes no more than 128 segments.
- Boards with long cut-outs start and finish much faster (Corne: 55 s less outside the search), with the same results.
- `--time-limit`: no second route with narrower tracks when the time is up already.

## [0.1.0] - 2026-12-25

First version. Results against Freerouting 2.6.0 on sixteen boards: README.

### Added
- Rules that a DSN does not carry (ADR-0024). Board JSON: optional `clearance` (nm) on a pad and `hole_clearance` in `rules`, and optional `hole` (nm) on
  a keep-out: a drilled hole without copper, with the clearance it asks for itself. Without them nothing changes. CLI: `--kicad-board FILE.kicad_pcb` for `route`, `bench` and `drc` takes them from the board. The `.kicad_pcb` importer reads clearances of
  pads and footprints and solder mask margins, and `sigil` takes the net classes from the `.kicad_pro`. Rust: `Pad::clearance`,
  `DesignRules::hole_clearance`, `Keepout::hole`, `Board::{pad_clearance, via_clearance}`, `kicad::{apply_net_classes, add_pad_rules}`.
- Without `pitchMm` / `--pitch-mm` the router takes a finer grid by itself on boards with pins that the usual one does not reach (ADR-0023).
- Optional `role` on a net in the board JSON (`ground`, `power`, `differential`, …; ADR-0021). CLI: `--intent auto|FILE`, `sigil intent`. With
  roles, supplies get wider tracks and differential pairs run side by side (ADR-0022; `--no-pairs`).
- Pads that are off-centre, turned by odd angles or irregular keep their outline: pad shape `polygon: { points, grow }` in the board JSON
  and the TypeScript types (ADR-0020). **Readers of the JSON have to handle the new kind**; such pads used to be a `rect`. Boards with them
  route differently. Rust: `PadShape::Polygon` (`PadShape` is no longer `Copy`), `Pad::reach`, `Pad::max_reach`.
- Native KiCad `.kicad_pcb` importer (`sigil_io::kicad`, CLI, desktop app) for KiCad 6–10: copper layers (`*.Cu`, `F&B.Cu`, `In*.Cu`),
  KiCad 6–9 net tables and KiCad 10 inline net names, legacy `(net_class …)` rules, `Edge.Cuts` outlines and cutouts (`gr_*` and `fp_*`),
  front/back rotated footprints and pads (`circle`, `rect`, `oval`, `roundrect`, `np_thru_hole`), pre-routed `segment`s, `arc`s and `via`s
  (with net-less copper kept as obstacles), copper pour `zone`s, and keep-out / no-pour rule areas.
- DRC (`drcJson`, `sigil drc`, TypeScript `DrcReport`): `via_in_pad` (via drill overlapping a small SMD pad of the same net) and
  `pad_entry` (a track whose copper overhangs the pad it ends in; `measured` is the overhang, `required` 0) DFM warnings;
  `is_clean` does not change.
- Pad drills: optional `drill` (nm) on a pad in the board JSON, read from `.kicad_pcb`. Where given, `hole_spacing` errors also cover
  via drills too close to pad holes, and the router keeps vias away from them. Rust: `Pad::drill`, `Pad::hole_reach`.
- Desktop: multi-attempt restarts (`1`/`2`/`4`/`8` in the UI, parallel on CPU without oversubscribing cores), plus a layer panel,
  cursor-centred wheel zoom, drag pan, real pad shapes, board boundary polygons and translucent plane fills.
- CLI: `--attempts` splits available CPU cores across parallel jobs and per-attempt `--threads` without oversubscribing.
- DRC (`drcJson`, `sigil drc`): `acute_angle` is also reported where a track ends in the middle of another track of its net. A warning, so
  `is_clean` does not change.
- `sigil bench`: `seconds.stages` says where the route time went (start, negotiation, salvage, cleanup, pushing, finish). Micro-benches of the
  CPU solver: `cargo bench -p sigil-router`.
- Sessions for boards from EasyEDA are written in its own unit (10 mil) and with its names of vias. Board JSON: optional
  `easyeda` on such boards, which `boardToSes` needs. Rust: `Board::easyeda`.
- Desktop: progress while routing, and a Stop button that keeps what is routed so far. Routing again starts from the board as it was opened.
- `routeJson` takes a third argument `on_progress`, called often with a `RouteProgress` as JSON; when it returns `false`, the route
  ends early with what is there by then (ADR-0019). New options: `pushPasses`, `seed`, `attempts`, `timeLimitMs`.
- TypeScript types for the JSON of the `sigil-wasm` package.
- Rust: `Router::with_watch`, `Progress`, `RouteResult::stopped`, `optimize::{Attempt, best}`, `parallel::map`.
  CLI: `--time-limit SECONDS`; `drc` takes `--plane-layer`, `--plane-clearance-mm`, `--thermal-gap-mm` and `--edge-clearance-mm`
  like `route`.
- Net classes can have their own via: read from `use_via` in a DSN, used by the router and
  written to the session. Board JSON: optional `via: { diameter, drill }` (nm) on a net; without
  it the net uses the via of `rules`. Rust: `Net::via`, `Board::via_of`, `ViaSize`. Boards whose
  classes name other vias than the first one route differently.

### Changed
- Holes without copper in a `.kicad_pcb` keep the hole clearance of the board; they were cut-outs with the clearance of the board edge.
- `min_hole_clearance` of a `.kicad_pro` was read as `hole_to_hole`; it is `hole_clearance` now, and `min_hole_to_hole` is read.
- Boards that stay incomplete for lack of room are routed again with tracks up to a fifth narrower, where the minimum width of the board is known and
  allows it (ADR-0024). Open connections are tried once more after the clean-up. Both take time only on boards with open connections.
- Routing results differ from before: moves that push nets aside no longer give up where touching pads were counted as apart (ADR-0024).
- Faster on boards with inner layers closed to tracks (planes), with the same results: 30 % less time on one such board (ADR-0015).
- The clean-up skips rounds of moves that no longer gain anything (ADR-0013): less time on some boards, the same number of vias
  on the test boards.
- Boards that do not converge are negotiated again, up to three times, for fewer open connections and more time (ADR-0012).
  Rust: `RouteOptions::renegotiations`, CLI: `--renegotiations`; `0` gives the old result. Boards that converge route as before.
- `routeJson` rejects options of a wrong type and unknown backends; they were ignored before.
- Inner layers that zones fill are used as planes also when the DSN marks them `signal`
  (ADR-0017): their nets are connected to them, and other tracks mostly keep off. More vias and
  more time on such boards; others route as before. Rust: `RouteOptions::zone_track_cost`, CLI:
  `--zone-track-cost`; `0` gives the old result.
- Pads that tracks have cut off from a pour of their net get short tracks into it as thermal
  spokes, as the last step (ADR-0016). Rust: `RouteOptions::add_spokes`, CLI: `--no-add-spokes`,
  `--thermal-gap-mm`. Boards without pours route as before.
- Boards with pours on more than one layer get fewer vias (9 % over 18 boards): pads on cut-off islands get short
  tracks on another layer before a via is tried (ADR-0016).
- `drcJson`: `starved_thermal` warnings count spokes as KiCad 10 does, so other pads than
  before are reported.
- Faster, with the same results: 30–40 % less time over the test boards, up to 3.5× on boards
  with very big nets (ADR-0015). Rust: `WavefrontSolver::solve_more`, with a default.
- Routing results differ from before: nets push each other aside in the clean-up, for 5–20 %
  fewer vias at about 1.5× the time (ADR-0013). Rust: `RouteOptions::push_passes`, CLI:
  `--push-passes`; `0` gives the old result.
- Routing results differ again: more kinds of those moves, for 10–30 % fewer vias at several times the
  time (ADR-0013). The default of `RouteOptions::push_passes` / `--push-passes` is 18 (was 4); `4` is fast.
- Routing results differ once more: about 7 % fewer vias for 30–60 % more time and 1 % more length (ADR-0013). The default of
  `push_passes` is 30 (was 18).
- Faster, with the same results: the distance bound of the searches uses SIMD (8–17 % less time on three boards).
- Faster, with the same results: searches towards big nets visit fewer cells (about 20 % less time on larger boards).
- Boards with planes: a clean-up step that cuts a pad off from a plane is dropped alone, not the whole clean-up with it. Fewer vias
  on some of them, also with `push_passes` 0 a different result.
- Attempts (`variants`) use via costs up to 4× the base, and the best one is chosen by starved pads
  before vias. Rust: `quality::Metrics::starved`.
- Pads that could not be left are reached around corners (ADR-0014). Rust:
  `RouteOptions::neck_width`, CLI: `--neck-width-mm`, for escapes narrower than the default
  width; off by default.
- `routeJson` returns the copper of nets that could be routed only in part, and gives up
  single connections instead of whole nets when a conflict cannot be solved (ADR-0012). Use
  `drcJson` (`unconnected`) to see whether something is missing. Boards that were routed
  completely come out as before, unless they needed more than about 15 iterations.
- Rust: `RouteResult::failed` lists nets with something missing; their copper is in `tracks`
  and `vias`. `RouteOptions` has `present_max` and `stall_iterations`; `max_iterations` is 200.
- CLI: `--present-max`, `--stall-iterations`.

### Fixed
- DSN import: files from EasyEDA load, in their real size and with their rules. (Sessions are not in its unit yet.)
- Pads that tracks cut off from a pour get their thermal spokes in more cases; `starved_thermal` in
  `drcJson` finds more of the pads that KiCad reports.
- Copper keeps the edge clearance, not the track clearance, from cut-outs inside the board
  (DSN files of KiCad). Board JSON: optional `cutout: true` on a keep-out; `drcJson` reports copper
  too close to one as `edge_clearance`.
- A net that its planes join completely is repaired when other nets cut the plane.
- Vias keep off the holes of through-hole pads of their own net (KiCad: `hole_to_hole`).
- DSN import: pins of components with a quoted name (`"J3-X1"-3`, as KiCad writes names with a
  hyphen) were left out of their nets without a word.
- DSN import: an outer layer of type `power` without a plane carries tracks; KiCad's rounded
  pads have their real size instead of up to 1 µm more (ADR-0014).
- `routeJson`: a net with a larger `clearance` than its neighbours keeps it from their pads,
  too (ADR-0011). Boards where all nets have the same clearance and at most one width besides
  the default route as before.

### Added
- CLI: `--edge-clearance-mm` for `route` and `bench` (JSON boards: `rules.edge_clearance`).
- Sigil JSON: optional `planes` (copper zones: `net`, `layer`, `outline`, `holes`; ADR-0010)
  and `rules.plane_clearance` / `rules.thermal_gap` (default 0.5 mm). `dsnToJson` fills
  `planes`; `routeJson` connects nets to planes on layers of kind `plane` and draws no
  tracks there; `drcJson` counts the real fill as a connection and has a new warning
  `starved_thermal`.
- Vias avoid small SMD pads of their own net (a cost, not a ban).
- Sigil JSON: optional `keepouts` (ADR-0008). `dsnToJson` fills it from DSN keep-outs;
  `routeJson` respects it; `drcJson` reports the new issue kind `keepout`.

### Changed
- `routeJson` backend `"auto"` (the default) now means CPU, as in the CLI and desktop app;
  it used to try WebGPU first. Same routes, faster (z80 in the browser: 7.7 s vs 41.9 s).
  Pass `"gpu"` to use WebGPU.
- **`routeJson` keeps `tracks` and `vias` already on the board**: it routes around them and
  only adds what is missing. It used to ignore them and add a second routing on top. Clear
  them first to route from scratch.
- `dsnToJson` rejects a DSN with an unsupported keep-out shape.
- `specctra::apply_ses` replaces the copper on the board; vias keep their own size in SES.

### Added
- `drcJson` output: new `issues` array (manufacturing / quality issues: `kind`, `layer`,
  `net`, `at`, `measured`, `required`; ADR-0007). Additive, but a result with error-level
  issues is no longer reported clean.
- Sigil JSON `rules`: optional `edge_clearance`, `hole_to_hole`, `min_annular_ring`
  (defaults 0.3 / 0.25 / 0.1 mm).

### Changed
- `routeJson` (no signature change): copper keeps `edge_clearance` from the board edge,
  close same-net vias are merged, smoothing no longer creates acute angles at T-joints.

### Changed
- `routeJson` output (no signature change): routes now get 45° corners and diagonal
  runs from the octilinear post-pass (ADR-0005), on by default; z80 length −6 %.

### Changed
- Default routing: `RouteOptions::batch` 16 and `batch_overlap` on (ADR-0006) — also
  for `routeJson`; same mean quality, different single results. CLI: `--batch-overlap`
  replaced by `--no-batch-overlap`; `--backend auto` (CLI, desktop) now means CPU.

### Changed (Rust API)
- `Router` has a public `executor` field (`Router::with_executor`); new module
  `sigil_router::parallel` (`Executor`, `Sequential`, `SyncSolver`),
  `WavefrontSolver::fork`, `RouteResult::parallel_nets`. CLI `--threads/-t`.
- `CpuSolver` now holds reusable buffers: write `CpuSolver::default()` instead of the
  unit value `CpuSolver`. New `WavefrontSolver::recycle` (default: drop) and
  `DistanceField::touched`; `DistanceField` equality compares distances only.

### Added
- CLI `--present-factor`, `--present-growth`, `--history-factor`.
- `RouteOptions::smooth` (default on; CLI `--no-smooth`) and `sigil_router::smooth`;
  `drc::ClearanceIndex` for incremental clearance queries.
- `RouteOptions::cleanup_length` (default on; CLI `--no-cleanup-length`): the via
  clean-up also takes shorter paths with as many vias. Attempts also vary the via cost.
- Restarts: `RouteOptions::seed`, `sigil_router::optimize::variants`,
  `quality::best`; CLI `--seed`, `--attempts/-a`, `--jobs/-j`, `bench` reports `attempts`.
- ADR-0002 prototype (Rust API and CLI only, no JS change): `SweepSolver` (exact
  directional sweeps, optional search window, `SweepStats`), `RouteOptions::batch` /
  `batch_overlap` (Jacobi PathFinder in batches; default `1` = unchanged output),
  `RouteResult::batches` and `sweep`, `WavefrontSolver::sweep_stats`. CLI: `--backend
  sweep`, `--window-margin`, `--batch`, `--batch-overlap`; `bench` reports `batches` and
  `sweep`.
- `WaveRequest::window` (Rust API; **every `WaveRequest` literal needs the field**): cells
  outside are impassable, in `step_cost`, `CpuSolver` and the WGSL shader (uniform
  `Params` gained the window). `RouteOptions::window_margin` (CLI `--window-margin`, all
  backends) grows a net's window while it stays in conflict and falls back to the whole
  grid when no terminal is inside; `RouteResult::window_fallbacks`. `SweepSolver` takes
  its window from the request (`SweepSolver::new` and `SweepStats::fallbacks` removed).
- Batched GPU path (ADR-0002): `WindowProblem` (window snapshot, CPU `solve_sweep`,
  local `backtrace`), `WavefrontSolver::batched` / `solve_batch` (default: CPU sweeps),
  WGSL `sweep.wgsl` behind `GpuSolver::solve_batch`. `GpuSolver::batched` defaults to
  **true**: `--backend gpu` now routes in lockstep batches with sweeps — same routing,
  z80 80.8 s instead of 248.9 s; set it to false for the old Bellman-Ford path.
  `GpuSolver::batch_stats`. `SweepSolver::batched`; CLI `--backend sweep` uses it.
- `RouteOptions::connection_window` and `window_max_margin` (CLI `--connection-window`,
  `--window-max-margin`): per-connection search windows and a cap on their growth.
  `RouteResult::pf_searches`, `pf_window_cells`, `grid_cells`; `bench` prints
  `pf_window_share`. The via clean-up always searches the whole grid.
- Quality metrics (`sigil_core::quality`): `measure` (vias, length, diagonal length, bends,
  mergeable splits, DRC), `compare` against a reference (via/length/bend ratios, `score` =
  mean of via and length ratios, only for clean results) with `Thresholds`. `sigil bench`
  prints a `quality` block with `--reference`, gates with `--max-vias-ratio` /
  `--max-length-ratio` (default 1.1) and exits 1 on failure with `--strict`.
- Geometric DRC + connectivity (`sigil_core::drc::check`): clearance on real shapes,
  unconnected connections. CLI `sigil drc <board> [--ses]`, `sigil bench <dsn>
  [--reference <ses>]` (JSON metrics), `sigil route` prints a DRC summary.
- WASM API: `drcJson(boardJson)`.
- Preferred routing direction per layer (grid `dir_extra`, WGSL binding 6,
  `RouteOptions::wrong_way_cost`, CLI `--wrong-way-cost`); `solver::Step` replaces the
  `via: bool` of `neighbours` / `step_cost`.
- Via clean-up passes after convergence (`RouteOptions::cleanup_passes`,
  `cleanup_via_cost`, CLI flags). Defaults retuned: `via_cost` 30, `wrong_way_cost` 0.5.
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
- Cells inside the clearance rings of two different nets' pads were usable by whichever
  ring was written first; they are now blocked for everyone.
