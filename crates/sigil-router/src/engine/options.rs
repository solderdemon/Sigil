//! What the router is asked ([`RouteOptions`]) and what it answers ([`RouteResult`]).

use sigil_core::{Board, NetId, Nm, Track, Via};

#[derive(Debug, Clone)]
pub struct RouteOptions {
    /// Grid pitch. `None` = derived from design rules: (track_width + clearance) / 2, or a half or a
    /// quarter of that where it does not reach all pins (ADR-0023).
    pub pitch: Option<Nm>,
    /// Cost of a layer change, in free cells.
    pub via_cost: u32,
    /// Cost of a layer change, in free cells, for nets that have a plane layer. Lower than
    /// `via_cost`: a pad should get its own short way into the plane, not a long track to
    /// the via of another one.
    pub plane_via_cost: u32,
    /// Extra cost, in free cells, of a step on an inner signal layer that zones fill
    /// ([`Board::zone_layers`]). Nets with a zone there are connected to it as to a plane
    /// layer, and the others may still cross it where they have to. When that leaves
    /// connections open, the board is routed again as with `0`, and the result with fewer
    /// of them counts. `0` = such a layer is a signal layer like any other, and its zones
    /// connect nothing.
    pub zone_track_cost: f32,
    /// Extra cost, in free cells, of a via in the copper of a small SMD pad of its own
    /// net, where it would draw the solder off the pad. Not a ban: sometimes it is the
    /// only way out.
    pub via_in_pad_cost: u32,
    /// Extra cost, in free cells, of a via where its hole in a plane takes away a thermal
    /// spoke of a pad there.
    pub via_at_spoke_cost: u32,
    /// Post-pass that gives pads left with too few thermal spokes new ones
    /// ([`crate::spokes`]).
    pub add_spokes: bool,
    /// PathFinder iteration budget (iteration 0 = initial routing).
    pub max_iterations: u32,
    /// Stop earlier when the number of nets in conflict has had no new low for this many
    /// iterations.
    pub stall_iterations: u32,
    /// How often to negotiate again, from the routing and the costs of the last time, when
    /// connections had to be given up to conflicts; ends when that connects no more.
    /// Boards that converge are not affected.
    pub renegotiations: u32,
    /// Initial weight of present congestion.
    pub present_factor: f32,
    /// Multiplier applied to `present_factor` after every iteration.
    pub present_growth: f32,
    /// Upper bound of the present-congestion weight. Without one it outgrows the history
    /// and then the cost cap of a cell: every conflict costs the same, whatever was
    /// learned, and the nets that are left swap places for ever.
    pub present_max: f32,
    /// History added to a conflicted cell after every iteration (in free-cell units).
    pub history_factor: f32,
    /// Extra cost of a step against the layer's preferred direction, in free cells.
    /// Copper layers alternate horizontal (F.Cu) / vertical / horizontal / …
    pub wrong_way_cost: f32,
    /// Via clean-up after convergence: passes over the nets with vias, each rerouted
    /// with this layer-change cost (in free cells) against everyone else's fixed copper;
    /// kept only if conflict-free with fewer vias. `0` passes = off.
    pub cleanup_passes: u32,
    pub cleanup_via_cost: u32,
    /// Nets routed against one congestion snapshot (ADR-0002): within a batch no net
    /// sees the others' new copper, as on a GPU that routes them all in one dispatch.
    /// `1` = classic sequential PathFinder (every net sees the ones before it).
    /// A batch only takes nets whose terminal bounding boxes, grown by
    /// [`BATCH_MARGIN`](super::BATCH_MARGIN) cells, are pairwise disjoint: nets that compete for the same
    /// space in one snapshot move away from each other together and oscillate.
    pub batch: u32,
    /// Batching rule, ADR-0002 experiment: let windows of a batch overlap and keep apart
    /// only nets that conflicted *with each other* in the previous iteration.
    pub batch_overlap: bool,
    /// Search window (ADR-0002): bounding box of the net's tree and unconnected
    /// terminals, grown by this many cells. Grows by the same amount for a net after
    /// every iteration it ends in conflict (as VPR grows bounding boxes; doubling made
    /// windows cover ~90 % of z80). A search that reaches no terminal is repeated on the whole grid.
    /// `None` = always the whole grid.
    pub window_margin: Option<u32>,
    /// With `window_margin`: window around *one connection* — the unconnected terminal
    /// nearest to the tree (Manhattan, ignoring layers) and the nearest tree cell — not
    /// around the whole tree and every unconnected terminal. Big nets otherwise get
    /// windows as large as the board.
    pub connection_window: bool,
    /// Upper bound for a grown window margin (cells); `None` = unbounded. Smaller windows
    /// mean less work per GPU dispatch but more vias. The via clean-up always searches
    /// the whole grid.
    pub window_max_margin: Option<u32>,
    /// Connection-based routing (ADR-0002): a net's terminals are split into 2-pin
    /// connections along a minimum spanning tree (Manhattan between pads) and every
    /// connection is searched at once, terminal to terminal, against the same snapshot —
    /// instead of growing a tree one connection after another. This is the parallelism a
    /// batched GPU needs; it gives up Steiner sharing inside a net. With
    /// `window_margin` each connection's window is the box of its two terminals.
    /// The via clean-up still grows trees.
    pub connections: bool,
    /// 45° steps (8-neighbourhood in the plane; see `solver::step_cost`). Diagonal
    /// segments stay clear of pads because a step may not cut past an impassable cell,
    /// and of other nets through wider footprints (see `geometry::footprints`).
    pub diagonal: bool,
    /// Extra cost of a 45° step, in free cells (on top of its `√2` length).
    pub diagonal_cost: f32,
    /// Cost of a 90° bend between consecutive in-plane steps, in free cells (a 45° bend
    /// costs half, a 135° one 1.5×). `0` = off. The search then runs on
    /// (cell, direction) states (ADR-0004): CPU A* only.
    pub bend_cost: f32,
    /// Variation of the net order (see [`crate::optimize`]). `0` = nets by increasing
    /// terminal half-perimeter (the deterministic default); any other value scales each
    /// net's half-perimeter by a pseudo-random factor in `[1/√2, √2]` before sorting, so
    /// nets of similar size swap places. Results move by ±15 % in vias with the order
    /// alone, which is what [`crate::optimize`] searches over.
    pub seed: u64,
    /// Geometric post-pass on the emitted copper ([`crate::smooth`]): 45° corners and
    /// straightened staircases where they are shorter and keep clearance.
    pub smooth: bool,
    /// Post-pass, with `smooth`, that moves vias and T-junctions to where their tracks are
    /// shorter ([`crate::slide`]).
    pub slide: bool,
    /// Lay differential pairs side by side before everything else ([`crate::pairs`]). Only nets
    /// whose role says that they are one.
    pub pairs: bool,
    /// Clean-up also takes a reroute with as many vias and a shorter path, and visits
    /// nets without vias: Freerouting-style optimisation against fixed copper.
    pub cleanup_length: bool,
    /// Passes of moves that push other nets aside (ADR-0013): for connections given up to
    /// a conflict, and in the clean-up. `0` = other nets' copper stays where it is.
    pub push_passes: u32,
    /// Narrowest track in an escape (ADR-0009) when not even the default width fits between
    /// the pads around it. `None` = the default width: the board may not allow less, and a
    /// DSN does not say.
    pub neck_width: Option<Nm>,
    /// Route only the open connections that end at these pads (indices into [`Board::pads`]; ADR-0026).
    /// `None` = all of the board.
    pub only: Option<Vec<usize>>,
}

impl Default for RouteOptions {
    fn default() -> Self {
        Self {
            pitch: None,
            via_cost: 30,
            plane_via_cost: 10,
            zone_track_cost: 10.0,
            via_in_pad_cost: 20,
            via_at_spoke_cost: 30,
            add_spokes: true,
            max_iterations: 200,
            stall_iterations: 40,
            renegotiations: 3,
            present_factor: 0.5,
            present_growth: 1.5,
            present_max: 300.0,
            history_factor: 1.0,
            wrong_way_cost: 0.5,
            cleanup_passes: 4,
            cleanup_via_cost: 100,
            // Jacobi batches of 16 with conflict pairs apart: on z80/m68k the same mean
            // quality as one net at a time (2026-12-14, 8 seeds), and their nets can be
            // routed in parallel (ADR-0006).
            batch: 16,
            batch_overlap: true,
            window_margin: None,
            connection_window: false,
            window_max_margin: None,
            connections: false,
            diagonal: false,
            diagonal_cost: 0.0,
            bend_cost: 0.0,
            seed: 0,
            smooth: true,
            slide: true,
            pairs: true,
            cleanup_length: true,
            push_passes: 30,
            neck_width: None,
            only: None,
        }
    }
}

/// What became of a selection ([`RouteOptions::only`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selected {
    /// Connections that were open at the selected pads, or that the new tracks cut out of pours there.
    pub connections: usize,
    /// Those that are open now.
    pub open: usize,
    /// Those of `connections` that the new tracks cut.
    pub cut: usize,
}

#[derive(Debug, Clone, Default)]
pub struct RouteResult {
    pub tracks: Vec<Track>,
    pub vias: Vec<Via>,
    /// Completely routed nets.
    pub routed: Vec<NetId>,
    /// Nets with at least one pad that could not be connected. What could be connected of
    /// them is in `tracks` and `vias`.
    pub failed: Vec<NetId>,
    /// Number of wavefront expansions (solver calls) — the unit of work we optimise.
    pub expansions: u32,
    /// Batches routed in PathFinder iterations (see [`RouteOptions::batch`]); with
    /// `batch == 1` equal to the number of net reroutes.
    pub batches: u32,
    /// Searches repeated on the whole grid because no terminal was inside the window.
    pub window_fallbacks: u32,
    /// PathFinder searches (not the via clean-up) and the sum of their window sizes in
    /// cells (whole grid when unwindowed) — the work a batched GPU would do.
    pub pf_searches: u32,
    pub pf_window_cells: u64,
    /// Cells of the routing grid.
    pub grid_cells: u64,
    /// PathFinder iterations run.
    pub iterations: u32,
    /// Nets of `failed` that lost connections to a conflict which the negotiation did not
    /// solve; the others have pads that cannot be reached at all.
    pub conflicts: usize,
    /// Nets routed on parallel workers (ADR-0006).
    pub parallel_nets: u32,
    /// The [`crate::Watch`] ended the route early: nets may be open that a full run connects,
    /// and the clean-up is not finished.
    pub stopped: bool,
    /// Set if only a selection was routed.
    pub selected: Option<Selected>,
    /// Counters of the sweep prototype, when it was the solver.
    pub sweep: Option<crate::SweepStats>,
}

impl RouteResult {
    /// Append the routed copper to `board`.
    pub fn apply(&self, board: &mut Board) {
        board.tracks.extend(self.tracks.iter().cloned());
        board.vias.extend(self.vias.iter().cloned());
    }

    /// Add what a later route found with the copper of this one in place.
    pub(super) fn append(&mut self, later: Self) {
        self.tracks.extend(later.tracks);
        self.vias.extend(later.vias);
        self.routed.extend(later.routed);
        self.routed.sort_unstable();
        self.routed.dedup();
        self.failed = later.failed;
        self.expansions += later.expansions;
        self.batches += later.batches;
        self.window_fallbacks += later.window_fallbacks;
        self.pf_searches += later.pf_searches;
        self.pf_window_cells += later.pf_window_cells;
        self.grid_cells = self.grid_cells.max(later.grid_cells);
        self.iterations += later.iterations;
        self.conflicts = later.conflicts;
        self.parallel_nets += later.parallel_nets;
        self.stopped = later.stopped;
        self.sweep = later.sweep.or(self.sweep.take());
    }
}
