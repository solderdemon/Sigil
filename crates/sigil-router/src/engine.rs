//! Net-by-net router on top of any [`WavefrontSolver`].
//!
//! Current algorithm (v0, deliberately simple — see ROADMAP for PathFinder / rip-up):
//! 1. Nets sorted by bounding-box half-perimeter (short nets first).
//! 2. Per net: grow a tree from the first pad; each iteration runs one multi-source
//!    wavefront from the whole tree and connects the nearest unconnected pad.
//! 3. The finished net claims the cells around its copper (clearance), so later
//!    nets route around it.

use sigil_core::{Board, LayerId, NetId, Nm, Point, Track, Via};
use tracing::{debug, info};

use crate::{
    CellIdx, DistanceField, RouteError, RoutingGrid, WaveRequest, WavefrontSolver,
    solver::{INF, neighbours, step_cost},
};

#[derive(Debug, Clone)]
pub struct RouteOptions {
    /// Grid pitch. `None` = derived from design rules: (track_width + clearance) / 2.
    pub pitch: Option<Nm>,
    /// Cost of a layer change, in "cells".
    pub via_cost: u32,
}

impl Default for RouteOptions {
    fn default() -> Self {
        Self {
            pitch: None,
            via_cost: 10,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RouteResult {
    pub tracks: Vec<Track>,
    pub vias: Vec<Via>,
    pub routed: Vec<NetId>,
    pub failed: Vec<NetId>,
    /// Number of wavefront expansions (solver calls) — the unit of work we optimise.
    pub expansions: u32,
}

impl RouteResult {
    /// Append the routed copper to `board`.
    pub fn apply(&self, board: &mut Board) {
        board.tracks.extend(self.tracks.iter().cloned());
        board.vias.extend(self.vias.iter().cloned());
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

        let mut nets: Vec<NetId> = board.nets.iter().map(|n| n.id).collect();
        nets.sort_by_key(|&n| half_perimeter(board, n));

        let mut out = RouteResult::default();
        for net in nets {
            let terminals: Vec<Vec<CellIdx>> = board
                .pads_of(net)
                .map(|p| p.layers.iter().map(|&l| grid.cell_of(p.at, l)).collect())
                .collect();
            if terminals.len() < 2 {
                continue;
            }
            match self.route_net(&mut grid, net, &terminals, &mut out).await? {
                Some(paths) => {
                    for path in &paths {
                        claim_path(&mut grid, board, net, path);
                        emit_geometry(&grid, board, net, path, &mut out);
                    }
                    out.routed.push(net);
                }
                None => {
                    debug!(?net, "net failed");
                    out.failed.push(net);
                }
            }
        }
        info!(
            routed = out.routed.len(),
            failed = out.failed.len(),
            "routing done"
        );
        Ok(out)
    }

    async fn route_net(
        &mut self,
        grid: &mut RoutingGrid,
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
                via_cost: self.options.via_cost,
            };
            let field = self.solver.solve(grid, &req).await?;
            out.expansions += 1;

            // Nearest unconnected terminal.
            let best = remaining
                .iter()
                .enumerate()
                .flat_map(|(k, cells)| cells.iter().map(move |&c| (k, c)))
                .min_by_key(|&(_, c)| field.dist[c as usize]);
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
            // Inconsistent field — should never happen with a correct solver.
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

/// Reserve clearance around the new copper so other nets keep away.
fn claim_path(grid: &mut RoutingGrid, board: &Board, net: NetId, path: &[CellIdx]) {
    let r = &board.rules;
    let (w, clr) = (board.track_width_of(net), board.clearance_of(net));
    // Centre-line distance another net's track must keep: our half width + clearance + its half width.
    let track_keepout = w / 2 + clr + r.track_width / 2;
    let via_keepout = r.via_diameter / 2 + clr + r.track_width / 2;
    for w in path.windows(2) {
        let (p, l0) = grid.center_of(w[0]);
        let (_, l1) = grid.center_of(w[1]);
        if l0 != l1 {
            // Through via: blocks every layer.
            let rect = sigil_core::Rect::from_center(p, 2 * via_keepout, 2 * via_keepout);
            for l in 0..grid.nl {
                grid.claim_rect(rect, LayerId(l as u8), net);
            }
        }
    }
    for &c in path {
        let (p, l) = grid.center_of(c);
        grid.claim_rect(
            sigil_core::Rect::from_center(p, 2 * track_keepout, 2 * track_keepout),
            l,
            net,
        );
    }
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

    #[test]
    fn routes_two_nets_on_two_layers() {
        let mut b = Board::with_signal_layers(
            Rect::new(Point::new(0, 0), Point::new(mm(20.0), mm(20.0))),
            2,
        );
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
}
