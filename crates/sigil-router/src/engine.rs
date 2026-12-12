//! Router: negotiated-congestion ("PathFinder") rip-up and reroute on top of any
//! [`WavefrontSolver`].
//!
//! * Pads are hard obstacles (grid `owner`); routed copper is **not** — nets may overlap
//!   while they negotiate.
//! * Each routed net has two *footprints*:
//!   - track footprint: cells where another net's centre line would violate clearance
//!     (within the track keep-out of our centre line, within the via keep-out of our vias);
//!   - via footprint: cells where another net's **via** would violate clearance (within the
//!     via keep-out of our centre line on any layer — through vias span all layers).
//!
//!   `occ[c]` / `vocc[c]` count how many nets' footprints cover cell `c`.
//! * A net is in **conflict** if its centre line is in another net's track footprint or one
//!   of its vias is in another net's via footprint. Both nets of a conflict are rerouted.
//! * Cost of entering a cell: `SCALE · (1 + history) · (1 + present · occ_others)`;
//!   a via additionally pays `SCALE · (1 + history) · present · vocc_others` (grid
//!   `via_penalty`), so negotiation also sees via clearance.
//!   After every iteration conflicted cells gain history and `present` grows, so nets
//!   that have alternatives move away until nobody conflicts (McMurchie & Ebeling, 1995).
//! * Iteration 0 routes all nets; later iterations rip up and reroute only conflicted
//!   or failed nets.
//! * Nets still in conflict when the iteration budget runs out are reported as failed
//!   and left out of the output, so the result is clearance-clean on the grid.
//!
//! Per net, a Steiner-ish tree grows from the first pad: each wavefront starts from the
//! whole tree and connects the nearest unconnected pad.

use std::collections::{HashMap, HashSet};

use sigil_core::{Board, LayerId, NetId, Nm, Point, Track, Via};
use tracing::{debug, info};

use crate::{
    CellIdx, DistanceField, RouteError, RoutingGrid, WaveRequest, WavefrontSolver,
    grid::BLOCKED,
    solver::{INF, neighbours, step_cost},
};

/// Fixed-point scale of the cost of one free cell.
const SCALE: f32 = 10.0;
/// Per-cell cost cap: keeps path sums far from `u32::MAX` (paths of up to ~4000 cells).
const MAX_CELL_COST: f32 = 1_000_000.0;

#[derive(Debug, Clone)]
pub struct RouteOptions {
    /// Grid pitch. `None` = derived from design rules: (track_width + clearance) / 2.
    pub pitch: Option<Nm>,
    /// Cost of a layer change, in free cells.
    pub via_cost: u32,
    /// PathFinder iteration budget (iteration 0 = initial routing).
    pub max_iterations: u32,
    /// Initial weight of present congestion.
    pub present_factor: f32,
    /// Multiplier applied to `present_factor` after every iteration.
    pub present_growth: f32,
    /// History added to a conflicted cell after every iteration (in free-cell units).
    pub history_factor: f32,
}

impl Default for RouteOptions {
    fn default() -> Self {
        Self {
            pitch: None,
            via_cost: 10,
            max_iterations: 40,
            present_factor: 0.5,
            present_growth: 1.5,
            history_factor: 1.0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RouteResult {
    pub tracks: Vec<Track>,
    pub vias: Vec<Via>,
    pub routed: Vec<NetId>,
    /// Unreachable nets plus nets still in conflict at the end.
    pub failed: Vec<NetId>,
    /// Number of wavefront expansions (solver calls) — the unit of work we optimise.
    pub expansions: u32,
    /// PathFinder iterations run.
    pub iterations: u32,
    /// Nets in conflict after the last iteration (subset of `failed`).
    pub conflicts: usize,
}

impl RouteResult {
    /// Append the routed copper to `board`.
    pub fn apply(&self, board: &mut Board) {
        board.tracks.extend(self.tracks.iter().cloned());
        board.vias.extend(self.vias.iter().cloned());
    }
}

struct NetState {
    id: NetId,
    terminals: Vec<Vec<CellIdx>>,
    paths: Vec<Vec<CellIdx>>,
    /// Deduplicated cells of the track footprint (counted once in `occ`).
    fp: Vec<CellIdx>,
    /// Deduplicated cells of the via footprint (counted once in `vocc`).
    vfp: Vec<CellIdx>,
    /// Cells (on every layer) where this net has a via.
    vias: Vec<CellIdx>,
    routed: bool,
}

/// Congestion state + the effective costs written into `grid.cost` / `grid.via_penalty`.
struct Congestion {
    base: Vec<u32>,
    history: Vec<f32>,
    occ: Vec<u16>,
    vocc: Vec<u16>,
    present: f32,
}

impl Congestion {
    #[inline]
    fn update(&self, grid: &mut RoutingGrid, c: usize) {
        if self.base[c] == BLOCKED {
            grid.cost[c] = BLOCKED;
            return;
        }
        let h = 1.0 + self.history[c];
        let v = SCALE * self.base[c] as f32 * h * (1.0 + self.present * self.occ[c] as f32);
        grid.cost[c] = v.clamp(1.0, MAX_CELL_COST) as u32;
        let vp = SCALE * h * self.present * self.vocc[c] as f32;
        grid.via_penalty[c] = vp.min(MAX_CELL_COST) as u32;
    }

    fn refresh_all(&self, grid: &mut RoutingGrid) {
        for c in 0..grid.cost.len() {
            self.update(grid, c);
        }
    }

    fn add(&mut self, grid: &mut RoutingGrid, net: &NetState, delta: i32) {
        for &c in &net.fp {
            let c = c as usize;
            self.occ[c] = (self.occ[c] as i32 + delta).max(0) as u16;
            self.update(grid, c);
        }
        for &c in &net.vfp {
            let c = c as usize;
            self.vocc[c] = (self.vocc[c] as i32 + delta).max(0) as u16;
            self.update(grid, c);
        }
    }
}

pub struct Router<S: WavefrontSolver> {
    pub solver: S,
    pub options: RouteOptions,
}

impl<S: WavefrontSolver> Router<S> {
    pub fn new(solver: S, options: RouteOptions) -> Self {
        Self { solver, options }
    }

    pub async fn route(&mut self, board: &Board) -> Result<RouteResult, RouteError> {
        let rules = &board.rules;
        let pitch = self
            .options
            .pitch
            .unwrap_or((rules.track_width + rules.clearance) / 2);
        let mut grid = RoutingGrid::from_board(board, pitch)?;
        info!(
            solver = self.solver.name(),
            nx = grid.nx,
            ny = grid.ny,
            nl = grid.nl,
            pitch,
            "routing grid built"
        );

        let mut order: Vec<NetId> = board.nets.iter().map(|n| n.id).collect();
        order.sort_by_key(|&n| half_perimeter(board, n));
        let mut nets: Vec<NetState> = order
            .into_iter()
            .map(|id| NetState {
                id,
                terminals: board
                    .pads_of(id)
                    .map(|p| p.layers.iter().map(|&l| grid.cell_of(p.at, l)).collect())
                    .collect(),
                paths: Vec::new(),
                fp: Vec::new(),
                vfp: Vec::new(),
                vias: Vec::new(),
                routed: false,
            })
            .filter(|n| n.terminals.len() >= 2)
            .collect();

        let mut cong = Congestion {
            base: grid.cost.clone(),
            history: vec![0.0; grid.len()],
            occ: vec![0; grid.len()],
            vocc: vec![0; grid.len()],
            present: self.options.present_factor,
        };
        cong.refresh_all(&mut grid);

        let mut out = RouteResult::default();
        let mut conflicted: Vec<bool> = vec![true; nets.len()];
        for iter in 0..self.options.max_iterations {
            out.iterations = iter + 1;
            let todo: Vec<usize> = (0..nets.len())
                .filter(|&k| conflicted[k] || !nets[k].routed)
                .collect();
            if todo.is_empty() {
                break;
            }
            for &k in &todo {
                cong.add(&mut grid, &nets[k], -1);
                let net = &mut nets[k];
                net.fp.clear();
                net.vfp.clear();
                net.vias.clear();
                net.paths.clear();
                net.routed = false;
                if let Some(paths) = self
                    .route_net(&grid, net.id, &net.terminals, &mut out)
                    .await?
                {
                    let (fp, vfp, vias) = footprints(&grid, board, net.id, &paths);
                    (net.fp, net.vfp, net.vias, net.paths, net.routed) =
                        (fp, vfp, vias, paths, true);
                    cong.add(&mut grid, &nets[k], 1);
                }
            }

            // Conflicts. Own footprints always cover own centre line / vias, hence `> 1`.
            let mut hot: Vec<CellIdx> = Vec::new();
            conflicted.iter_mut().for_each(|c| *c = false);
            for net in &nets {
                hot.extend(
                    net.paths
                        .iter()
                        .flatten()
                        .filter(|&&c| cong.occ[c as usize] > 1),
                );
                hot.extend(net.vias.iter().filter(|&&c| cong.vocc[c as usize] > 1));
            }
            hot.sort_unstable();
            hot.dedup();
            // Blame both sides of every conflict at a hot cell: a net whose centre line (via)
            // is there, paired with a *different* net whose track (via) footprint covers it.
            let hot_set: HashSet<CellIdx> = hot.iter().copied().collect();
            let mut at: HashMap<CellIdx, [Vec<usize>; 4]> = HashMap::new(); // line, fp, via, vfp
            for (k, net) in nets.iter().enumerate() {
                let lists: [&mut dyn Iterator<Item = &CellIdx>; 4] = [
                    &mut net.paths.iter().flatten(),
                    &mut net.fp.iter(),
                    &mut net.vias.iter(),
                    &mut net.vfp.iter(),
                ];
                for (kind, cells) in lists.into_iter().enumerate() {
                    for c in cells.filter(|c| hot_set.contains(c)) {
                        let slot = &mut at.entry(*c).or_default()[kind];
                        if slot.last() != Some(&k) {
                            slot.push(k);
                        }
                    }
                }
            }
            for [line, fp, via, vfp] in at.values() {
                for (users, covers) in [(line, fp), (via, vfp)] {
                    for &a in users {
                        for &b in covers.iter().filter(|&&b| b != a) {
                            conflicted[a] = true;
                            conflicted[b] = true;
                        }
                    }
                }
            }
            let n_conf = conflicted.iter().filter(|&&c| c).count();
            let n_fail = nets.iter().filter(|n| !n.routed).count();
            info!(
                iter,
                rerouted = todo.len(),
                conflicts = n_conf,
                unroutable = n_fail,
                expansions = out.expansions,
                "PathFinder iteration"
            );
            if n_conf == 0 {
                break;
            }
            for &c in &hot {
                cong.history[c as usize] += self.options.history_factor;
            }
            tracing::trace!(hot = hot.len(), "hot cells");
            cong.present *= self.options.present_growth;
            cong.refresh_all(&mut grid);
        }

        for (k, net) in nets.iter().enumerate() {
            if net.routed && !conflicted[k] {
                for path in &net.paths {
                    emit_geometry(&grid, board, net.id, path, &mut out);
                }
                out.routed.push(net.id);
            } else {
                if conflicted[k] {
                    out.conflicts += 1;
                }
                debug!(net = ?net.id, routed = net.routed, "net failed");
                out.failed.push(net.id);
            }
        }
        info!(
            routed = out.routed.len(),
            failed = out.failed.len(),
            iterations = out.iterations,
            "routing done"
        );
        Ok(out)
    }

    async fn route_net(
        &mut self,
        grid: &RoutingGrid,
        net: NetId,
        terminals: &[Vec<CellIdx>],
        out: &mut RouteResult,
    ) -> Result<Option<Vec<Vec<CellIdx>>>, RouteError> {
        let mut tree: Vec<CellIdx> = terminals[0].clone();
        let mut remaining: Vec<&Vec<CellIdx>> = terminals[1..].iter().collect();
        let mut paths = Vec::new();

        while !remaining.is_empty() {
            let req = WaveRequest {
                net: net.0,
                sources: tree.clone(),
                via_cost: self.options.via_cost * SCALE as u32,
                targets: remaining.iter().flat_map(|t| t.iter().copied()).collect(),
            };
            let field = self.solver.solve(grid, &req).await?;
            out.expansions += 1;

            // Nearest unconnected terminal; ties by cell index (matches the CPU early exit).
            let best = remaining
                .iter()
                .enumerate()
                .flat_map(|(k, cells)| cells.iter().map(move |&c| (k, c)))
                .min_by_key(|&(_, c)| (field.dist[c as usize], c));
            let Some((k, target)) = best else { break };
            if field.dist[target as usize] == INF {
                return Ok(None);
            }
            let path = backtrace(grid, &req, &field, target);
            tree.extend(path.iter().copied());
            tree.extend(remaining[k].iter().copied());
            remaining.swap_remove(k);
            paths.push(path);
        }
        Ok(Some(paths))
    }
}

fn half_perimeter(board: &Board, net: NetId) -> Nm {
    let (mut x0, mut y0, mut x1, mut y1) = (Nm::MAX, Nm::MAX, Nm::MIN, Nm::MIN);
    for p in board.pads_of(net) {
        x0 = x0.min(p.at.x);
        y0 = y0.min(p.at.y);
        x1 = x1.max(p.at.x);
        y1 = y1.max(p.at.y);
    }
    if x0 > x1 { 0 } else { (x1 - x0) + (y1 - y0) }
}

/// Walk downhill from `target` to a source. Prefers going straight to reduce bends.
pub fn backtrace(
    grid: &RoutingGrid,
    req: &WaveRequest,
    field: &DistanceField,
    target: CellIdx,
) -> Vec<CellIdx> {
    let mut path = vec![target];
    let mut cur = target;
    let mut last_delta: i64 = 0;
    while field.dist[cur as usize] != 0 {
        let d_cur = field.dist[cur as usize];
        let mut chosen = None;
        for (n, via) in neighbours(grid, cur) {
            let dn = field.dist[n as usize];
            if dn == INF {
                continue;
            }
            // Stepping n -> cur must explain d_cur exactly.
            let Some(c) = step_cost(grid, req, cur, via) else {
                break;
            };
            if dn.checked_add(c) == Some(d_cur) {
                let delta = n as i64 - cur as i64;
                if chosen.is_none() || delta == last_delta {
                    chosen = Some((n, delta));
                }
            }
        }
        let Some((n, delta)) = chosen else {
            debug_assert!(false, "backtrace stuck at cell {cur}");
            break;
        };
        last_delta = delta;
        path.push(n);
        cur = n;
    }
    path.reverse();
    path
}

/// `(track footprint, via footprint, via cells)` of a routed net; see the module docs.
/// Exact on the grid: a cell is in a footprint iff its centre is strictly closer than the
/// required centre-to-centre distance.
fn footprints(
    grid: &RoutingGrid,
    board: &Board,
    net: NetId,
    paths: &[Vec<CellIdx>],
) -> (Vec<CellIdx>, Vec<CellIdx>, Vec<CellIdx>) {
    let r = &board.rules;
    let (w, clr) = (board.track_width_of(net), board.clearance_of(net));
    let other_w = r.track_width;
    // Centre-to-centre distances that must be kept.
    let track_track = w / 2 + clr + other_w / 2;
    let via_track = r.via_diameter / 2 + clr + other_w / 2; // our via ↔ their track
    let track_via = w / 2 + clr + r.via_diameter / 2; // our track ↔ their via
    let via_via = r.via_diameter + clr;

    let (mut fp, mut vfp, mut vias) = (Vec::new(), Vec::new(), Vec::new());
    for path in paths {
        for &c in path {
            let (p, l) = grid.center_of(c);
            fp.extend(grid.cells_within(p, track_track, l.0 as u32));
            for layer in 0..grid.nl {
                vfp.extend(grid.cells_within(p, track_via, layer));
            }
        }
        for s in path.windows(2) {
            let (p, l0) = grid.center_of(s[0]);
            let (_, l1) = grid.center_of(s[1]);
            if l0 != l1 {
                for layer in 0..grid.nl {
                    fp.extend(grid.cells_within(p, via_track, layer));
                    vfp.extend(grid.cells_within(p, via_via, layer));
                    vias.push(grid.idx(grid.coords(s[0]).0, grid.coords(s[0]).1, layer));
                }
            }
        }
    }
    for v in [&mut fp, &mut vfp, &mut vias] {
        v.sort_unstable();
        v.dedup();
    }
    (fp, vfp, vias)
}

/// Cells → straight track segments + vias.
fn emit_geometry(
    grid: &RoutingGrid,
    board: &Board,
    net: NetId,
    path: &[CellIdx],
    out: &mut RouteResult,
) {
    if path.len() < 2 {
        return;
    }
    let rules = &board.rules;
    let width = board.track_width_of(net);
    let first = LayerId(0);
    let last = LayerId((grid.nl - 1) as u8);
    let pts: Vec<(Point, LayerId)> = path.iter().map(|&c| grid.center_of(c)).collect();

    let mut seg_start = pts[0];
    for i in 1..pts.len() {
        let (prev, cur) = (pts[i - 1], pts[i]);
        if prev.1 != cur.1 {
            if seg_start.0 != prev.0 {
                out.tracks.push(Track {
                    start: seg_start.0,
                    end: prev.0,
                    width,
                    layer: prev.1,
                    net,
                });
            }
            if out
                .vias
                .last()
                .is_none_or(|v| v.at != prev.0 || v.net != net)
            {
                out.vias.push(Via {
                    at: prev.0,
                    diameter: rules.via_diameter,
                    drill: rules.via_drill,
                    from: first,
                    to: last,
                    net,
                });
            }
            seg_start = cur;
            continue;
        }
        let is_end = i == pts.len() - 1;
        let bends = !is_end && {
            let next = pts[i + 1];
            next.1 != cur.1 || direction(prev.0, cur.0) != direction(cur.0, next.0)
        };
        if is_end || bends {
            out.tracks.push(Track {
                start: seg_start.0,
                end: cur.0,
                width,
                layer: cur.1,
                net,
            });
            seg_start = cur;
        }
    }
}

fn direction(a: Point, b: Point) -> (i64, i64) {
    ((b.x - a.x).signum(), (b.y - a.y).signum())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CpuSolver;
    use sigil_core::{Net, Pad, PadShape, Rect, mm};

    fn pad(x: f64, y: f64, net: u32, layer: u8) -> Pad {
        Pad {
            name: None,
            at: Point::new(mm(x), mm(y)),
            shape: PadShape::Rect {
                w: mm(1.0),
                h: mm(1.0),
            },
            layers: vec![LayerId(layer)],
            net: Some(NetId(net)),
        }
    }

    fn board(layers: u8) -> Board {
        Board::with_signal_layers(
            Rect::new(Point::new(0, 0), Point::new(mm(20.0), mm(20.0))),
            layers,
        )
    }

    #[test]
    fn routes_two_nets_on_two_layers() {
        let mut b = board(2);
        b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
        b.pads = vec![
            pad(2.0, 10.0, 1, 0),
            pad(18.0, 10.0, 1, 0),
            pad(10.0, 2.0, 2, 0),
            pad(10.0, 18.0, 2, 1),
        ];

        let mut router = Router::new(CpuSolver, RouteOptions::default());
        let res = pollster::block_on(router.route(&b)).unwrap();
        assert_eq!(res.failed, vec![]);
        assert_eq!(res.routed.len(), 2);
        assert!(!res.tracks.is_empty());
        assert!(!res.vias.is_empty(), "net B must change layers");
    }

    /// Single layer, two nets whose straight lines cross, but there is room to detour:
    /// negotiation must push one around the other instead of failing.
    #[test]
    fn negotiation_resolves_a_crossing_with_a_detour() {
        let mut b = board(1);
        b.nets = vec![Net::new(NetId(1), "A"), Net::new(NetId(2), "B")];
        // A: left→right through the middle. B: from just above the middle to the bottom-right,
        // so B's shortest path would cut through A.
        b.pads = vec![
            pad(2.0, 10.0, 1, 0),
            pad(18.0, 10.0, 1, 0),
            pad(6.0, 6.0, 2, 0),
            pad(6.0, 14.0, 2, 0),
        ];
        let mut router = Router::new(CpuSolver, RouteOptions::default());
        let res = pollster::block_on(router.route(&b)).unwrap();
        // B can go around A's left pad; both nets must end up routed and conflict-free.
        assert_eq!(res.failed, vec![], "iterations: {}", res.iterations);
        assert_eq!(res.routed.len(), 2);
    }
}
