//! Native KiCad `.kicad_pcb` importer and exporter (KiCad 6–10 S-expression format).
//!
//! Coordinates in `.kicad_pcb` are in millimetres, Y-down — matching `sigil-core`'s
//! orientation directly (`mm(x)` → integer nanometres).
//!
//! Reads copper layers, nets, legacy net classes, `Edge.Cuts` outline and interior
//! cutouts, footprints → pads (with drills), pre-routed `segment`s and `via`s, copper
//! pour `zone`s (`Plane`), and rule-area keep-outs (`Keepout`). [`write_pcb`] writes
//! newly routed `segment`s and `via`s back into the original `.kicad_pcb` text.
//!
//! TODO: slots are read as round holes of their larger side.

use std::collections::HashMap;

use sigil_core::{
    Board, DesignRules, Keepout, Layer, LayerId, LayerKind, Net, NetId, Nm, Pad, PadShape, Plane,
    Point, Rect, Track, Via, ViaSize, mm, point_in_polygon,
};

use crate::{
    IoError,
    sexpr::{self, Sexpr},
};

/// Tolerance for chaining `Edge.Cuts` line/arc endpoints (10 µm).
const CHAIN_TOL: Nm = 10_000;
/// Least number of segments that stand for a circle.
const CIRCLE_SEGS: usize = 32;
/// Least number of segments that stand for an arc or a curve.
const ARC_SEGS: usize = 16;
/// Most segments that stand for an arc or a circle.
const MAX_SEGS: usize = 128;
/// How far these may be from the arc, where that takes no more than [`MAX_SEGS`]: KiCad's DRC knows
/// the arc itself.
const ARC_ERROR: f64 = 500.0;

fn bad(msg: impl Into<String>) -> IoError {
    IoError::Parse {
        line: 0,
        col: 0,
        msg: msg.into(),
    }
}

fn num(node: &Sexpr, i: usize) -> Option<f64> {
    node.atom(i)?.parse::<f64>().ok()
}

fn pt_xy(node: &Sexpr) -> Option<(f64, f64)> {
    Some((num(node, 0)?, num(node, 1)?))
}

fn pt_nm(node: &Sexpr) -> Option<Point> {
    let (x, y) = pt_xy(node)?;
    Some(Point::new(mm(x), mm(y)))
}

/// KiCad Y-down rotation: positive `deg` is counter-clockwise on screen
/// (`(1, 0)` → `(0, -1)` at 90°).
fn rotate_kicad(p: (f64, f64), deg: f64) -> (f64, f64) {
    if deg == 0.0 {
        return p;
    }
    let (s, c) = deg.to_radians().sin_cos();
    (p.0 * c + p.1 * s, -p.0 * s + p.1 * c)
}

/// Layer lookup with KiCad wildcard expansion (`*.Cu`, `F&B.Cu`, `In*.Cu`).
struct LayerMap {
    by_name: HashMap<String, LayerId>,
    all_copper: Vec<LayerId>,
    outer: Vec<LayerId>,
    inner: Vec<LayerId>,
}

impl LayerMap {
    fn from_board(layers: &[Layer]) -> Self {
        let by_name = layers.iter().map(|l| (l.name.clone(), l.id)).collect();
        let all_copper: Vec<LayerId> = layers.iter().map(|l| l.id).collect();
        let mut outer = Vec::new();
        if let Some(first) = layers.first() {
            outer.push(first.id);
        }
        if layers.len() > 1
            && let Some(last) = layers.last()
        {
            outer.push(last.id);
        }
        let inner = if layers.len() > 2 {
            layers[1..layers.len() - 1].iter().map(|l| l.id).collect()
        } else {
            Vec::new()
        };
        Self {
            by_name,
            all_copper,
            outer,
            inner,
        }
    }

    fn get(&self, name: &str) -> Option<LayerId> {
        self.by_name.get(name).copied()
    }

    fn resolve_list(&self, node: &Sexpr) -> Vec<LayerId> {
        let mut out = Vec::new();
        for name in node.atoms() {
            match name {
                "*.Cu" => out.extend_from_slice(&self.all_copper),
                "F&B.Cu" => out.extend_from_slice(&self.outer),
                "In*.Cu" => out.extend_from_slice(&self.inner),
                other => {
                    if let Some(id) = self.get(other) {
                        out.push(id);
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// Net lookup unifying KiCad 6–9 (top-level `(net <id> "<name>")` table, numeric IDs on
/// copper) and KiCad 10 (no top-level table; items carry `(net "<name>")` directly).
struct NetTable {
    has_table: bool,
    by_id: HashMap<u32, NetId>,
    by_name: HashMap<String, usize>,
    next_id: u32,
}

impl NetTable {
    fn from_root(root: &Sexpr, board: &mut Board) -> Self {
        let mut table = Self {
            has_table: false,
            by_id: HashMap::new(),
            by_name: HashMap::new(),
            next_id: 1,
        };
        for n in root.children("net") {
            table.has_table = true;
            let Some(raw_id) = n.atom(0).and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            table.next_id = table.next_id.max(raw_id.saturating_add(1));
            if raw_id == 0 {
                continue;
            }
            let name = n.atom(1).unwrap_or("").to_string();
            let id = NetId(raw_id);
            let idx = board.nets.len();
            table.by_id.insert(raw_id, id);
            if !name.is_empty() {
                table.by_name.insert(name.clone(), idx);
            }
            board.nets.push(Net::new(id, name));
        }
        table
    }

    fn intern_name(&mut self, name: &str, board: &mut Board) -> Option<NetId> {
        if name.is_empty() {
            return None;
        }
        if let Some(&idx) = self.by_name.get(name) {
            return Some(board.nets[idx].id);
        }
        let id = NetId(self.next_id);
        self.next_id += 1;
        let idx = board.nets.len();
        self.by_name.insert(name.to_string(), idx);
        self.by_id.insert(id.0, id);
        board.nets.push(Net::new(id, name));
        Some(id)
    }

    fn resolve(
        &mut self,
        net_node: Option<&Sexpr>,
        fallback_name: Option<&str>,
        board: &mut Board,
    ) -> Option<NetId> {
        if self.has_table {
            if let Some(tok) = net_node.and_then(|n| n.atom(0)) {
                if let Ok(raw_id) = tok.parse::<u32>() {
                    if raw_id == 0 {
                        return None;
                    }
                    if let Some(&id) = self.by_id.get(&raw_id) {
                        return Some(id);
                    }
                    let name = net_node
                        .and_then(|n| n.atom(1))
                        .or(fallback_name)
                        .unwrap_or("");
                    let id = NetId(raw_id);
                    self.next_id = self.next_id.max(raw_id.saturating_add(1));
                    let idx = board.nets.len();
                    self.by_id.insert(raw_id, id);
                    if !name.is_empty() {
                        self.by_name.insert(name.to_string(), idx);
                    }
                    board.nets.push(Net::new(id, name));
                    return Some(id);
                }
                return self.intern_name(tok, board);
            }
            fallback_name.and_then(|name| self.intern_name(name, board))
        } else {
            let name = net_node.and_then(|n| n.atom(0)).or(fallback_name)?;
            self.intern_name(name, board)
        }
    }
}

/// Raw `Edge.Cuts` loops and open segments collected from the board and its footprints.
#[derive(Default)]
struct EdgeCuts {
    loops: Vec<Vec<Point>>,
    segments: Vec<Vec<Point>>,
}

impl EdgeCuts {
    fn into_loops(mut self) -> Vec<Vec<Point>> {
        self.loops.extend(chain_segments(self.segments));
        self.loops
    }
}

/// Rule-area cutouts that forbid copper pours (`copperpour not_allowed`) and punch windows
/// in overlapping [`Plane`]s.
struct PourCutout {
    layers: Vec<LayerId>,
    outline: Vec<Point>,
}

/// Parse a KiCad `.kicad_pcb` file into a [`Board`].
pub fn from_str(src: &str) -> Result<Board, IoError> {
    let root = sexpr::parse(src)?;
    if root.head() != Some("kicad_pcb") {
        return Err(bad("expected top-level `(kicad_pcb ...)`"));
    }

    let mut board = Board {
        rules: DesignRules::default(),
        ..Board::default()
    };

    // 1. Copper layers.
    let layers_node = root
        .child("layers")
        .ok_or_else(|| bad("missing `(layers ...)`"))?;
    for entry in layers_node.args() {
        let Some(name) = entry.atom(0) else { continue };
        let kind_str = entry.atom(1).unwrap_or("");
        let is_copper =
            matches!(kind_str, "signal" | "power" | "mixed" | "jumper") || name.ends_with(".Cu");
        if !is_copper {
            continue;
        }
        let kind = if kind_str == "power" {
            LayerKind::Plane
        } else {
            LayerKind::Signal
        };
        let id = LayerId(board.layers.len() as u8);
        board.layers.push(Layer {
            id,
            name: name.to_string(),
            kind,
        });
    }
    if board.layers.is_empty() {
        return Err(bad("no copper layers in `(layers ...)`"));
    }
    let layer_map = LayerMap::from_board(&board.layers);

    // 2. Nets (KiCad 6–9 top-level table if present; KiCad 10 discovers nets inline).
    let mut nets = NetTable::from_root(&root, &mut board);

    // 3. Default rules from legacy KiCad 5/6 `(net_class "Default" ...)` (before reading vias
    //    that may omit explicit sizes); per-net class overrides are applied once all nets exist.
    apply_default_net_class(&root, &mut board);

    // 4. Footprints (and legacy `module`) → pads, NPTH cutouts, footprint zones & Edge.Cuts.
    let mut edge_cuts = EdgeCuts::default();
    let mut pour_cutouts: Vec<PourCutout> = Vec::new();
    let mut zone_clearances: Option<Nm> = None;
    let mut zone_thermal_gaps: Option<Nm> = None;

    let mask_margin = root
        .child("setup")
        .and_then(|s| length(s, "pad_to_mask_clearance"));
    for fp in root.children("footprint").chain(root.children("module")) {
        parse_footprint(
            fp,
            mask_margin,
            &layer_map,
            &mut nets,
            &mut edge_cuts,
            &mut pour_cutouts,
            &mut zone_clearances,
            &mut zone_thermal_gaps,
            &mut board,
        );
    }

    // 5. Pre-routed copper: segments, arcs and vias. Net-less copper becomes a keep-out
    //    obstacle (as in `specctra`) so the router never shorts across it.
    let obstacle = |outline: Vec<Point>, diameter: Nm, layers: Vec<LayerId>| Keepout {
        outline,
        holes: Vec::new(),
        grow: diameter / 2,
        layers,
        tracks: true,
        vias: true,
        cutout: false,
        hole: None,
    };

    for seg in root.children("segment") {
        let Some(start) = seg.child("start").and_then(pt_nm) else {
            continue;
        };
        let Some(end) = seg.child("end").and_then(pt_nm) else {
            continue;
        };
        let Some(width) = seg.child("width").and_then(|w| num(w, 0)).map(mm) else {
            continue;
        };
        let Some(layer) = seg
            .child("layer")
            .and_then(|l| l.atom(0))
            .and_then(|name| layer_map.get(name))
        else {
            continue;
        };
        if let Some(net) = nets.resolve(seg.child("net"), None, &mut board) {
            board.tracks.push(Track {
                start,
                end,
                width,
                layer,
                net,
            });
        } else {
            board
                .keepouts
                .push(obstacle(vec![start, end], width, vec![layer]));
        }
    }

    for arc in root.children("arc") {
        let (Some(start), Some(mid), Some(end)) = (
            arc.child("start").and_then(pt_nm),
            arc.child("mid").and_then(pt_nm),
            arc.child("end").and_then(pt_nm),
        ) else {
            continue;
        };
        let Some(width) = arc.child("width").and_then(|w| num(w, 0)).map(mm) else {
            continue;
        };
        let Some(layer) = arc
            .child("layer")
            .and_then(|l| l.atom(0))
            .and_then(|name| layer_map.get(name))
        else {
            continue;
        };
        let pts = arc_points(start, mid, end, ARC_SEGS);
        if let Some(net) = nets.resolve(arc.child("net"), None, &mut board) {
            for w in pts.windows(2) {
                if w[0] != w[1] {
                    board.tracks.push(Track {
                        start: w[0],
                        end: w[1],
                        width,
                        layer,
                        net,
                    });
                }
            }
        } else {
            board.keepouts.push(obstacle(pts, width, vec![layer]));
        }
    }

    for v in root.children("via") {
        let Some(at) = v.child("at").and_then(pt_nm) else {
            continue;
        };
        let diameter = v
            .child("size")
            .and_then(|s| num(s, 0))
            .map(mm)
            .unwrap_or(board.rules.via_diameter);
        let drill = v
            .child("drill")
            .and_then(|d| num(d, 0))
            .map(mm)
            .unwrap_or(board.rules.via_drill);
        let layers = v
            .child("layers")
            .map(|l| layer_map.resolve_list(l))
            .unwrap_or_else(|| layer_map.all_copper.clone());
        let (Some(&from), Some(&to)) = (layers.first(), layers.last()) else {
            continue;
        };
        if let Some(net) = nets.resolve(v.child("net"), None, &mut board) {
            board.vias.push(Via {
                at,
                diameter,
                drill,
                from,
                to,
                net,
            });
        } else {
            board.keepouts.push(obstacle(vec![at], diameter, layers));
        }
    }

    // Copper that is drawn on the board.
    let to_board = |p: (f64, f64)| Point::new(mm(p.0), mm(p.1));
    for (node, shapes) in drawn_shapes(&root, "gr_", to_board) {
        let net = nets.resolve(node.child("net"), None, &mut board);
        let layers = shape_layers(node, &layer_map);
        push_copper(shapes, &layers, net, &mut board);
    }
    for text in root.children("gr_text") {
        let layers = shape_layers(text, &layer_map);
        if let Some(outline) = text_box(text).filter(|_| !layers.is_empty()) {
            push_copper(vec![(outline, 0)], &layers, None, &mut board);
        }
    }

    // 6. Zones → keep-outs, pour windows and copper planes.
    for zone in root.children("zone") {
        parse_zone(
            zone,
            |p| Point::new(mm(p.0), mm(p.1)),
            &layer_map,
            &mut nets,
            &mut pour_cutouts,
            &mut zone_clearances,
            &mut zone_thermal_gaps,
            &mut board,
        );
    }
    if let Some(c) = zone_clearances {
        board.rules.plane_clearance = c;
    }
    if let Some(g) = zone_thermal_gaps {
        board.rules.thermal_gap = g;
    }
    for cut in &pour_cutouts {
        let Some(cut_bb) = points_bbox(&cut.outline) else {
            continue;
        };
        for plane in &mut board.planes {
            if cut.layers.contains(&plane.layer)
                && points_bbox(&plane.outline).is_some_and(|bb| rects_overlap(bb, cut_bb))
            {
                plane.holes.push(cut.outline.clone());
            }
        }
    }

    // 7. Per-net `(net_class ...)` rules (after all nets have been discovered).
    apply_custom_net_classes(&root, &nets, &mut board);

    // 8. Board outline and interior cutouts from `Edge.Cuts`.
    collect_edge_cuts(
        &root,
        "gr_rect",
        "gr_poly",
        "gr_circle",
        "gr_line",
        "gr_arc",
        "gr_curve",
        |p| Point::new(mm(p.0), mm(p.1)),
        &mut edge_cuts,
    );
    let mut loops = edge_cuts.into_loops();
    loops.retain(|p| p.len() >= 3);
    loops.sort_by(|a, b| polygon_area(b).total_cmp(&polygon_area(a)));
    // A loop within a board is cut out of it. One beside it is another board of a panel.
    let mut pieces: Vec<Vec<Point>> = Vec::new();
    for (i, edge) in loops.iter().enumerate() {
        let depth = loops[..i].iter().filter(|o| mostly_inside(edge, o)).count();
        if depth % 2 == 0 {
            pieces.push(edge.clone());
            continue;
        }
        board.keepouts.push(Keepout {
            outline: edge.clone(),
            holes: Vec::new(),
            grow: 0,
            layers: Vec::new(),
            tracks: true,
            vias: true,
            cutout: true,
            hole: None,
        });
    }
    if let Some(around) = points_bbox(&pieces.concat()) {
        let mut pieces = pieces.into_iter();
        board.outline = around;
        board.boundary = pieces.next().unwrap_or_default();
        board.extra_boundaries = pieces.collect();
    }

    // Fallback outline from pads if `Edge.Cuts` was absent.
    if board.boundary.is_empty() {
        let mut bb: Option<Rect> = None;
        for pad in &board.pads {
            let r = pad.shape.bbox(pad.at);
            bb = Some(match bb {
                Some(acc) => rect_union(acc, r),
                None => r,
            });
        }
        let Some(r) = bb else {
            return Err(bad("board has neither `Edge.Cuts` nor pads"));
        };
        board.outline = r.inflate(mm(1.0));
    }

    Ok(board)
}

fn net_class_values(nc: &Sexpr) -> (Option<Nm>, Option<Nm>, Option<Nm>, Option<Nm>) {
    let field = |name| {
        nc.child(name)
            .and_then(|c| num(c, 0))
            .filter(|&v| v > 0.0)
            .map(mm)
    };
    (
        field("clearance"),
        field("trace_width"),
        field("via_dia"),
        field("via_drill"),
    )
}

fn apply_default_net_class(root: &Sexpr, board: &mut Board) {
    for nc in root.children("net_class") {
        if nc.atom(0) != Some("Default") {
            continue;
        }
        let (clearance, trace_width, via_dia, via_drill) = net_class_values(nc);
        if let Some(c) = clearance {
            board.rules.clearance = c;
        }
        if let Some(w) = trace_width {
            board.rules.track_width = w;
        }
        if let Some(d) = via_dia {
            board.rules.via_diameter = d;
        }
        if let Some(d) = via_drill {
            board.rules.via_drill = d;
        }
    }
}

fn apply_custom_net_classes(root: &Sexpr, nets: &NetTable, board: &mut Board) {
    for nc in root.children("net_class") {
        if nc.atom(0) == Some("Default") {
            continue;
        }
        let (clearance, trace_width, via_dia, via_drill) = net_class_values(nc);
        let via = via_dia.map(|diameter| ViaSize {
            diameter,
            drill: via_drill.unwrap_or(board.rules.via_drill),
        });
        for add in nc.children("add_net") {
            if let Some(net_name) = add.atom(0)
                && let Some(&idx) = nets.by_name.get(net_name)
            {
                let net = &mut board.nets[idx];
                if let Some(w) = trace_width {
                    net.track_width = Some(w);
                }
                if let Some(c) = clearance {
                    net.clearance = Some(c);
                }
                if let Some(v) = via {
                    net.via = Some(v);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_footprint(
    fp: &Sexpr,
    mask_margin: Option<Nm>,
    layer_map: &LayerMap,
    nets: &mut NetTable,
    edge_cuts: &mut EdgeCuts,
    pour_cutouts: &mut Vec<PourCutout>,
    zone_clearances: &mut Option<Nm>,
    zone_thermal_gaps: &mut Option<Nm>,
    board: &mut Board,
) {
    let (fx, fy, fa) = fp
        .child("at")
        .map(|a| {
            (
                num(a, 0).unwrap_or(0.0),
                num(a, 1).unwrap_or(0.0),
                num(a, 2).unwrap_or(0.0),
            )
        })
        .unwrap_or((0.0, 0.0, 0.0));
    let to_board = |p: (f64, f64)| {
        let (rx, ry) = rotate_kicad(p, fa);
        Point::new(mm(fx + rx), mm(fy + ry))
    };

    let reference = fp
        .children("property")
        .find(|p| p.atom(0) == Some("Reference"))
        .and_then(|p| p.atom(1))
        .or_else(|| {
            fp.children("fp_text")
                .find(|t| t.atom(0) == Some("reference"))
                .and_then(|t| t.atom(1))
        })
        .unwrap_or("");

    for pad in fp.children("pad") {
        let num_str = pad.atom(0).unwrap_or("");
        let pad_type = pad.atom(1).unwrap_or("");
        let shape_str = pad.atom(2).unwrap_or("");

        let (px, py, pa) = pad
            .child("at")
            .map(|a| {
                (
                    num(a, 0).unwrap_or(0.0),
                    num(a, 1).unwrap_or(0.0),
                    num(a, 2).unwrap_or(0.0),
                )
            })
            .unwrap_or((0.0, 0.0, 0.0));
        let at = to_board((px, py));

        if pad_type == "np_thru_hole" {
            if let Some((w, h)) = pad.child("drill").and_then(drill_size) {
                // A slot is a line with round ends.
                let half = (w.max(h) - w.min(h)) / 2.0;
                let axis = if w > h { (half, 0.0) } else { (0.0, half) };
                let (dx, dy) = rotate_kicad(axis, pa);
                let (dx, dy) = (mm(dx), mm(dy));
                board.keepouts.push(Keepout {
                    outline: if half > 0.0 {
                        vec![
                            Point::new(at.x - dx, at.y - dy),
                            Point::new(at.x + dx, at.y + dy),
                        ]
                    } else {
                        vec![at]
                    },
                    holes: Vec::new(),
                    grow: mm(w.min(h) / 2.0),
                    layers: Vec::new(),
                    tracks: true,
                    vias: true,
                    cutout: false,
                    hole: Some(own_clearance(pad, fp).unwrap_or(0).max(0)),
                });
                // Some have copper around the hole, though it is not plated.
                let size = pad.child("size").and_then(pt_xy).unwrap_or((w, h));
                if size.0 > w + 0.001 || size.1 > h + 0.001 {
                    let shape = pad_shape(shape_str, size, 0.25, pa, (0.0, 0.0));
                    let layers = pad.child("layers").map(|l| layer_map.resolve_list(l));
                    board.pads.push(Pad {
                        name: None,
                        at,
                        shape,
                        layers: layers.unwrap_or_default(),
                        net: None,
                        drill: None,
                        clearance: pad_room(pad, fp, mask_margin),
                    });
                }
            }
            continue;
        }

        let layers = pad
            .child("layers")
            .map(|l| layer_map.resolve_list(l))
            .unwrap_or_default();
        if layers.is_empty() {
            continue;
        }

        let Some((w_mm, h_mm)) = pad.child("size").and_then(pt_xy) else {
            continue;
        };
        let rratio = pad
            .child("roundrect_rratio")
            .and_then(|r| num(r, 0))
            .unwrap_or(0.25)
            .clamp(0.0, 0.5);
        // The copper may be off the hole, which is what stands at the pad's position.
        let offset = pad
            .child("drill")
            .and_then(|d| d.child("offset"))
            .and_then(pt_xy)
            .unwrap_or((0.0, 0.0));
        let shape = pad_shape(shape_str, (w_mm, h_mm), rratio, pa, offset);
        let net = nets.resolve(pad.child("net"), None, board);

        let name = if !reference.is_empty() && !num_str.is_empty() {
            Some(format!("{reference}-{num_str}"))
        } else {
            None
        };

        let of = board.pads.len();
        board.pads.push(Pad {
            name,
            at,
            shape,
            layers,
            net,
            drill: if pad_type == "thru_hole" {
                pad.child("drill").and_then(drill_diameter)
            } else {
                None
            },
            clearance: pad_room(pad, fp, mask_margin),
        });

        // The rest of a custom pad; its size is that of the anchor.
        if let Some(primitives) = pad.child("primitives") {
            let place = |p: (f64, f64)| {
                let (x, y) = rotate_kicad((p.0 + offset.0, p.1 + offset.1), pa);
                Point::new(at.x + mm(x), at.y + mm(y))
            };
            for (_, shapes) in drawn_shapes(primitives, "gr_", place) {
                push_copper(shapes, &board.pads[of].layers.clone(), net, board);
            }
        }
    }

    // Drawn copper, as in antennas and closed jumpers, has no net, whatever pads it touches.
    for (node, shapes) in drawn_shapes(fp, "fp_", to_board) {
        push_copper(shapes, &shape_layers(node, layer_map), None, board);
    }

    for zone in fp.children("zone") {
        parse_zone(
            zone,
            to_board,
            layer_map,
            nets,
            pour_cutouts,
            zone_clearances,
            zone_thermal_gaps,
            board,
        );
    }

    collect_edge_cuts(
        fp,
        "fp_rect",
        "fp_poly",
        "fp_circle",
        "fp_line",
        "fp_arc",
        "fp_curve",
        to_board,
        edge_cuts,
    );
}

/// The length in the child `name` of `node`, in mm there.
fn length(node: &Sexpr, name: &str) -> Option<Nm> {
    node.child(name).and_then(|c| num(c, 0)).map(mm)
}

/// The clearance of a pad, or that of its footprint.
fn own_clearance(pad: &Sexpr, footprint: &Sexpr) -> Option<Nm> {
    length(pad, "clearance").or_else(|| length(footprint, "clearance"))
}

/// The room that a pad asks for itself: its own clearance or that of its footprint, and at least
/// the opening in the solder mask, where a track of another net would lie bare.
///
/// KiCad also takes a clearance here that is *smaller* than that of the nets. The model has only
/// more ([`Pad::clearance`]), so such a pad keeps what the nets ask for.
fn pad_room(pad: &Sexpr, footprint: &Sexpr, mask_margin: Option<Nm>) -> Option<Nm> {
    let own = |name| length(pad, name).or_else(|| length(footprint, name));
    let open = pad
        .child("layers")
        .is_some_and(|l| l.atoms().any(|n| n.ends_with(".Mask")));
    let margin = own("solder_mask_margin").or(mask_margin).filter(|_| open);
    own_clearance(pad, footprint).max(margin).filter(|&c| c > 0)
}

/// `(drill D)`, `(drill D (offset …))` or `(drill oval W H)`: the hole's diameter, the larger
/// side of a slot (conservative for hole spacing).
/// TODO: slot shapes. The pad's position is the hole; [`pad_shape`] knows its offset.
fn drill_diameter(node: &Sexpr) -> Option<Nm> {
    drill_size(node).map(|(w, h)| mm(w.max(h)))
}

/// Width and height of a hole, in mm.
fn drill_size(node: &Sexpr) -> Option<(f64, f64)> {
    let (w, h) = if node.atom(0) == Some("oval") {
        let w = num(node, 1)?;
        (w, num(node, 2).unwrap_or(w))
    } else {
        let d = num(node, 0)?;
        (d, d)
    };
    (w > 0.0 && h > 0.0).then_some((w, h))
}

/// `offset`: of the copper from the pad's position, in the pad's own axes.
fn pad_shape(
    kind: &str,
    (w_mm, h_mm): (f64, f64),
    rratio: f64,
    angle_deg: f64,
    offset: (f64, f64),
) -> PadShape {
    let norm = angle_deg.rem_euclid(180.0);
    let near_0 = norm < 0.01 || (180.0 - norm) < 0.01;
    let near_90 = (norm - 90.0).abs() < 0.01;

    let centred = offset == (0.0, 0.0);
    if kind == "circle" && centred {
        return PadShape::Circle {
            d: mm(w_mm.max(h_mm)),
        };
    }

    if centred && (near_0 || near_90) {
        let (w, h) = if near_90 {
            (mm(h_mm), mm(w_mm))
        } else {
            (mm(w_mm), mm(h_mm))
        };
        match kind {
            "oval" => {
                if w == h {
                    PadShape::Circle { d: w }
                } else {
                    PadShape::RoundRect {
                        w,
                        h,
                        r: w.min(h) / 2,
                    }
                }
            }
            "roundrect" => {
                let r = ((w.min(h) as f64) * rratio).round() as Nm;
                if r <= 0 {
                    PadShape::Rect { w, h }
                } else if w == h && 2 * r >= w {
                    PadShape::Circle { d: w }
                } else {
                    PadShape::RoundRect {
                        w,
                        h,
                        r: r.min(w.min(h) / 2),
                    }
                }
            }
            _ => PadShape::Rect { w, h },
        }
    } else {
        // Off-centre or turned by an odd angle: the corners of the core, grown by the radius.
        let least = w_mm.min(h_mm);
        let r = match kind {
            "circle" | "oval" => least / 2.0,
            "roundrect" => least * rratio,
            _ => 0.0,
        };
        let (x, y) = (w_mm / 2.0 - r, h_mm / 2.0 - r);
        let mut points: Vec<Point> = [(-x, -y), (x, -y), (x, y), (-x, y)]
            .map(|p| rotate_kicad((p.0 + offset.0, p.1 + offset.1), angle_deg))
            .map(|p| Point::new(mm(p.0), mm(p.1)))
            .to_vec();
        points.dedup();
        if points.len() > 1 && points.first() == points.last() {
            points.pop();
        }
        PadShape::Polygon {
            points,
            grow: mm(r),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_zone(
    zone: &Sexpr,
    map_pt: impl Fn((f64, f64)) -> Point + Copy,
    layer_map: &LayerMap,
    nets: &mut NetTable,
    pour_cutouts: &mut Vec<PourCutout>,
    zone_clearances: &mut Option<Nm>,
    zone_thermal_gaps: &mut Option<Nm>,
    board: &mut Board,
) {
    // The first polygon is the outline, the others are cut out of it.
    let mut polygons = zone
        .children("polygon")
        .filter_map(|p| parse_pts(p, map_pt));
    let Some(outline) = polygons.next() else {
        return;
    };
    let holes: Vec<_> = polygons.filter(|h| h.len() > 2).collect();
    if outline.len() < 3 {
        return;
    }

    let layers: Vec<LayerId> = if let Some(l) = zone.child("layers") {
        layer_map.resolve_list(l)
    } else if let Some(name) = zone.child("layer").and_then(|l| l.atom(0)) {
        layer_map.get(name).into_iter().collect()
    } else {
        Vec::new()
    };
    if layers.is_empty() {
        return;
    }

    if let Some(ko) = zone.child("keepout") {
        let tracks = ko.child("tracks").and_then(|t| t.atom(0)) == Some("not_allowed");
        let vias = ko.child("vias").and_then(|v| v.atom(0)) == Some("not_allowed");
        let no_pour = ko.child("copperpour").and_then(|p| p.atom(0)) == Some("not_allowed");
        if tracks || vias {
            board.keepouts.push(Keepout {
                outline: outline.clone(),
                holes: holes.clone(),
                grow: 0,
                layers: layers.clone(),
                tracks,
                vias,
                cutout: false,
                hole: None,
            });
        }
        if no_pour {
            pour_cutouts.push(PourCutout { layers, outline });
        }
        return;
    }

    let net_name = zone.child("net_name").and_then(|n| n.atom(0));
    let Some(net) = nets.resolve(zone.child("net"), net_name, board) else {
        return;
    };

    if let Some(c) = zone
        .child("connect_pads")
        .and_then(|cp| cp.child("clearance"))
        .and_then(|c| num(c, 0))
        .filter(|&v| v > 0.0)
        .map(mm)
    {
        *zone_clearances = Some(zone_clearances.map_or(c, |prev| prev.max(c)));
    }
    if let Some(g) = zone
        .child("fill")
        .and_then(|f| f.child("thermal_gap"))
        .and_then(|g| num(g, 0))
        .filter(|&v| v > 0.0)
        .map(mm)
    {
        *zone_thermal_gaps = Some(zone_thermal_gaps.map_or(g, |prev| prev.max(g)));
    }

    for layer in layers {
        board.planes.push(Plane {
            net,
            layer,
            outline: outline.clone(),
            holes: holes.clone(),
        });
    }
}

fn parse_pts(container: &Sexpr, map_pt: impl Fn((f64, f64)) -> Point + Copy) -> Option<Vec<Point>> {
    let pts = container.child("pts")?;
    let mut out = Vec::new();
    for node in pts.args() {
        let point = |name| node.child(name).and_then(pt_xy).map(map_pt);
        match node.head() {
            Some("xy") => out.extend(pt_xy(node).map(map_pt)),
            Some("arc") => {
                if let (Some(a), Some(m), Some(b)) = (point("start"), point("mid"), point("end")) {
                    out.extend(arc_points(a, m, b, ARC_SEGS));
                }
            }
            _ => {}
        }
    }
    out.dedup();
    if out.len() > 1 && out.first() == out.last() {
        out.pop();
    }
    Some(out)
}

/// The copper layers that a drawing is on.
fn shape_layers(node: &Sexpr, layer_map: &LayerMap) -> Vec<LayerId> {
    let layers = node.child("layer").or_else(|| node.child("layers"));
    layers
        .map(|l| layer_map.resolve_list(l))
        .unwrap_or_default()
}

/// An outline and what it is grown by.
type Drawn = (Vec<Point>, Nm);

/// The drawings `<prefix>line`, `…rect`, `…poly`, `…circle`, `…arc` and `…curve` in `container`, each as
/// outlines with what they are grown by: a polygon if it is filled, one capsule per line if not.
fn drawn_shapes<'a>(
    container: &'a Sexpr,
    prefix: &str,
    map_pt: impl Fn((f64, f64)) -> Point + Copy,
) -> Vec<(&'a Sexpr, Vec<Drawn>)> {
    let mut out = Vec::new();
    for node in container.args() {
        let Some(kind) = node.head().and_then(|h| h.strip_prefix(prefix)) else {
            continue;
        };
        let raw = |name: &str| node.child(name).and_then(pt_xy);
        let point = |name: &str| raw(name).map(map_pt);
        let (outline, closed) = match kind {
            "line" => match (point("start"), point("end")) {
                (Some(a), Some(b)) => (vec![a, b], false),
                _ => continue,
            },
            "arc" => match (point("start"), point("mid"), point("end")) {
                (Some(a), Some(m), Some(b)) => (arc_points(a, m, b, ARC_SEGS), false),
                _ => continue,
            },
            "curve" => match parse_pts(node, map_pt) {
                Some(points) => (curve_points(&points, ARC_SEGS), false),
                None => continue,
            },
            "rect" => match (raw("start"), raw("end")) {
                (Some(a), Some(b)) => {
                    let corners = [a, (b.0, a.1), b, (a.0, b.1)];
                    (corners.map(map_pt).to_vec(), true)
                }
                _ => continue,
            },
            "poly" => match parse_pts(node, map_pt) {
                Some(points) => (points, true),
                None => continue,
            },
            "circle" => match (point("center"), point("end")) {
                (Some(c), Some(e)) => {
                    let r = ((e.x - c.x) as f64).hypot((e.y - c.y) as f64).round() as Nm;
                    (circle_polygon(c, r.max(1), CIRCLE_SEGS), true)
                }
                _ => continue,
            },
            _ => continue,
        };
        if outline.is_empty() {
            continue;
        }
        let stroke = node.child("stroke").and_then(|s| length(s, "width"));
        let grow = stroke.or_else(|| length(node, "width")).unwrap_or(0).max(0) / 2;
        // Old files do not say; there a polygon is filled and the rest is not.
        let filled = match node.child("fill") {
            Some(f) => {
                let of = f.child("type").unwrap_or(f);
                !matches!(of.atom(0), Some("none" | "no"))
            }
            None => kind == "poly",
        };
        let shapes = if closed && filled && outline.len() > 2 {
            vec![(outline, grow)]
        } else {
            let ends = outline.len() - usize::from(!closed);
            let next = |i: usize| outline[(i + 1) % outline.len()];
            (0..ends)
                .map(|i| (vec![outline[i], next(i)], grow))
                .collect()
        };
        out.push((node, shapes));
    }
    out
}

/// The box around a text, about as big as KiCad's own font makes it.
fn text_box(text: &Sexpr) -> Option<Vec<Point>> {
    let at = text.child("at")?;
    let (x, y) = pt_xy(at)?;
    let effects = text.child("effects")?;
    let (h, w) = effects.child("font")?.child("size").and_then(pt_xy)?;
    let lines: Vec<&str> = text.atom(0)?.split('\n').collect();
    let longest = lines.iter().map(|l| l.chars().count()).max()?;
    let (width, height) = (
        w * longest as f64,
        h * (1.2 + 1.62 * (lines.len() - 1) as f64),
    );
    let justify: Vec<&str> = (effects.child("justify"))
        .map(|j| j.atoms().collect())
        .unwrap_or_default();
    let is = |j| justify.contains(&j);
    // Mirrored text runs to the left.
    let ahead = if is("mirror") { -1.0 } else { 1.0 };
    let cx = match (is("left"), is("right")) {
        (true, _) => ahead * width / 2.0,
        (_, true) => -ahead * width / 2.0,
        _ => 0.0,
    };
    let cy = match (is("top"), is("bottom")) {
        (true, _) => height / 2.0,
        (_, true) => -height / 2.0,
        _ => 0.0,
    };
    let (dx, dy) = (width / 2.0, height / 2.0);
    let corners = [(-dx, -dy), (dx, -dy), (dx, dy), (-dx, dy)];
    let turn = num(at, 2).unwrap_or(0.0);
    let place = |(a, b): (f64, f64)| {
        let (a, b) = rotate_kicad((cx + a, cy + b), turn);
        Point::new(mm(x + a), mm(y + b))
    };
    Some(corners.map(place).to_vec())
}

/// Copper that is no pad in the file is one here, without a name: it is as much in the way of other nets.
fn push_copper(shapes: Vec<Drawn>, layers: &[LayerId], net: Option<NetId>, board: &mut Board) {
    if layers.is_empty() {
        return;
    }
    for (outline, grow) in shapes {
        let at = outline[0];
        let relative = |p: Point| Point::new(p.x - at.x, p.y - at.y);
        board.pads.push(Pad {
            name: None,
            at,
            shape: PadShape::Polygon {
                points: outline.into_iter().map(relative).collect(),
                grow,
            },
            layers: layers.to_vec(),
            net,
            drill: None,
            clearance: None,
        });
    }
}

fn is_edge_cuts(node: &Sexpr) -> bool {
    node.child("layer").and_then(|l| l.atom(0)) == Some("Edge.Cuts")
}

/// Collect `Edge.Cuts` shapes from `container` (top-level `gr_*` or footprint `fp_*`).
#[allow(clippy::too_many_arguments)]
fn collect_edge_cuts(
    container: &Sexpr,
    rect_tag: &str,
    poly_tag: &str,
    circle_tag: &str,
    line_tag: &str,
    arc_tag: &str,
    curve_tag: &str,
    map_pt: impl Fn((f64, f64)) -> Point + Copy,
    out: &mut EdgeCuts,
) {
    for rect in container.children(rect_tag).filter(|n| is_edge_cuts(n)) {
        if let (Some(a), Some(b)) = (
            rect.child("start").and_then(pt_xy),
            rect.child("end").and_then(pt_xy),
        ) {
            out.loops.push(vec![
                map_pt((a.0, a.1)),
                map_pt((b.0, a.1)),
                map_pt((b.0, b.1)),
                map_pt((a.0, b.1)),
            ]);
        }
    }

    for poly in container.children(poly_tag).filter(|n| is_edge_cuts(n)) {
        if let Some(pts) = parse_pts(poly, map_pt)
            && pts.len() >= 3
        {
            out.loops.push(pts);
        }
    }

    for circle in container.children(circle_tag).filter(|n| is_edge_cuts(n)) {
        if let (Some(c), Some(e)) = (
            circle.child("center").and_then(pt_xy).map(map_pt),
            circle.child("end").and_then(pt_xy).map(map_pt),
        ) {
            let r = ((e.x - c.x) as f64).hypot((e.y - c.y) as f64).round() as Nm;
            if r > 0 {
                out.loops.push(circle_polygon(c, r, CIRCLE_SEGS));
            }
        }
    }

    for line in container.children(line_tag).filter(|n| is_edge_cuts(n)) {
        if let (Some(a), Some(b)) = (
            line.child("start").and_then(pt_xy).map(map_pt),
            line.child("end").and_then(pt_xy).map(map_pt),
        ) && a != b
        {
            out.segments.push(vec![a, b]);
        }
    }

    for arc in container.children(arc_tag).filter(|n| is_edge_cuts(n)) {
        if let (Some(a), Some(m), Some(b)) = (
            arc.child("start").and_then(pt_xy).map(map_pt),
            arc.child("mid").and_then(pt_xy).map(map_pt),
            arc.child("end").and_then(pt_xy).map(map_pt),
        ) {
            out.segments.push(arc_points(a, m, b, ARC_SEGS));
        }
    }

    for curve in container.children(curve_tag).filter(|n| is_edge_cuts(n)) {
        if let Some(points) = parse_pts(curve, map_pt).map(|c| curve_points(&c, ARC_SEGS)) {
            out.segments.push(points);
        }
    }
}

/// Are most corners of `inner` within `outer`?
fn mostly_inside(inner: &[Point], outer: &[Point]) -> bool {
    let within = inner.iter().filter(|&&p| point_in_polygon(p, outer));
    2 * within.count() > inner.len()
}

/// Sample a cubic Bézier curve given by its four control points into a polyline.
fn curve_points(control: &[Point], steps: usize) -> Vec<Point> {
    let &[a, b, c, d] = control else {
        return control.to_vec();
    };
    let at = |t: f64, of: fn(Point) -> Nm| {
        let u = 1.0 - t;
        let (near, far) = (u * u * u * of(a) as f64, t * t * t * of(d) as f64);
        let between = 3.0 * u * t * (u * of(b) as f64 + t * of(c) as f64);
        (near + between + far).round() as Nm
    };
    let mut points: Vec<Point> = (0..=steps)
        .map(|i| i as f64 / steps as f64)
        .map(|t| Point::new(at(t, |p| p.x), at(t, |p| p.y)))
        .collect();
    points.dedup();
    points
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.min.x <= b.max.x && b.min.x <= a.max.x && a.min.y <= b.max.y && b.min.y <= a.max.y
}

/// Segments for `angle` (radians) of a circle: at least `least`, more for a big radius.
fn segments_for(radius: f64, angle: f64, least: usize) -> usize {
    let step = 2.0 * (1.0 - ARC_ERROR / radius.max(ARC_ERROR)).acos();
    ((angle.abs() / step).ceil() as usize).clamp(least, MAX_SEGS)
}

fn circle_polygon(center: Point, radius: Nm, least: usize) -> Vec<Point> {
    let r = radius as f64;
    let n = segments_for(r, std::f64::consts::TAU, least);
    (0..n)
        .map(|i| {
            let a = std::f64::consts::TAU * (i as f64) / (n as f64);
            Point::new(
                center.x + (r * a.cos()).round() as Nm,
                center.y + (r * a.sin()).round() as Nm,
            )
        })
        .collect()
}

/// Sample a circular arc passing through `start`, `mid`, `end` into a polyline.
fn arc_points(start: Point, mid: Point, end: Point, least: usize) -> Vec<Point> {
    let (ax, ay) = (start.x as f64, start.y as f64);
    let (bx, by) = (mid.x as f64, mid.y as f64);
    let (cx, cy) = (end.x as f64, end.y as f64);
    let d = 2.0 * (ax * (by - cy) + bx * (cy - ay) + cx * (ay - by));
    if d.abs() < 1e-3 {
        return vec![start, end];
    }
    let a2 = ax * ax + ay * ay;
    let b2 = bx * bx + by * by;
    let c2 = cx * cx + cy * cy;
    let ux = (a2 * (by - cy) + b2 * (cy - ay) + c2 * (ay - by)) / d;
    let uy = (a2 * (cx - bx) + b2 * (ax - cx) + c2 * (bx - ax)) / d;
    let r = (ax - ux).hypot(ay - uy);

    let a0 = (ay - uy).atan2(ax - ux);
    let am = (by - uy).atan2(bx - ux);
    let a1 = (cy - uy).atan2(cx - ux);

    // Choose sweep direction (CCW or CW) that passes through `am`.
    let norm = |x: f64| x.rem_euclid(std::f64::consts::TAU);
    let ccw_m = norm(am - a0);
    let ccw_1 = norm(a1 - a0);
    let sweep = if ccw_m <= ccw_1 {
        ccw_1
    } else {
        ccw_1 - std::f64::consts::TAU
    };

    let steps = segments_for(r, sweep, least);
    let mut pts = Vec::with_capacity(steps + 1);
    pts.push(start);
    for i in 1..steps {
        let ang = a0 + sweep * (i as f64) / (steps as f64);
        pts.push(Point::new(
            (ux + r * ang.cos()).round() as Nm,
            (uy + r * ang.sin()).round() as Nm,
        ));
    }
    pts.push(end);
    pts
}

fn near(a: Point, b: Point) -> bool {
    (a.x - b.x).abs() <= CHAIN_TOL && (a.y - b.y).abs() <= CHAIN_TOL
}

/// Chain unordered open polylines into closed polygon loops.
fn chain_segments(mut segs: Vec<Vec<Point>>) -> Vec<Vec<Point>> {
    let mut loops = Vec::new();
    while let Some(mut chain) = segs.pop() {
        loop {
            let head = *chain.first().unwrap();
            let tail = *chain.last().unwrap();
            if chain.len() >= 3 && near(head, tail) {
                chain.pop();
                loops.push(chain);
                break;
            }
            let found = segs.iter().enumerate().find_map(|(i, s)| {
                let (s0, s1) = (*s.first()?, *s.last()?);
                if near(tail, s0) {
                    Some((i, false))
                } else if near(tail, s1) {
                    Some((i, true))
                } else {
                    None
                }
            });
            let Some((idx, rev)) = found else {
                break;
            };
            let mut next = segs.swap_remove(idx);
            if rev {
                next.reverse();
            }
            chain.extend_from_slice(&next[1..]);
        }
    }
    loops
}

fn polygon_area(pts: &[Point]) -> f64 {
    (0..pts.len())
        .map(|i| {
            let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
            p.x as f64 * q.y as f64 - q.x as f64 * p.y as f64
        })
        .sum::<f64>()
        .abs()
        / 2.0
}

fn rect_union(a: Rect, b: Rect) -> Rect {
    Rect::new(
        Point::new(a.min.x.min(b.min.x), a.min.y.min(b.min.y)),
        Point::new(a.max.x.max(b.max.x), a.max.y.max(b.max.y)),
    )
}

fn points_bbox(pts: &[Point]) -> Option<Rect> {
    let &first = pts.first()?;
    let mut r = Rect::new(first, first);
    for &p in pts {
        r = rect_union(r, Rect::new(p, p));
    }
    Some(r)
}

/// Apply design rules from a KiCad project file (`.kicad_pro`, JSON) onto `board`.
///
/// Reads `board.design_settings.rules` (`min_track_width`, `min_copper_edge_clearance`,
/// `min_hole_clearance`, `min_hole_to_hole`, `min_via_annular_width`) when present and positive.
/// The net classes are [`apply_net_classes`].
pub fn apply_kicad_pro(board: &mut Board, src: &str) -> Result<(), IoError> {
    let doc: serde_json::Value = serde_json::from_str(src)?;
    let Some(rules) = doc
        .get("board")
        .and_then(|b| b.get("design_settings"))
        .and_then(|ds| ds.get("rules"))
        .and_then(|r| r.as_object())
    else {
        return Ok(());
    };
    let pos_mm = |key: &str| -> Option<Nm> {
        let v = rules.get(key)?.as_f64()?;
        (v.is_finite() && v > 0.0).then(|| mm(v))
    };
    if let Some(w) = pos_mm("min_track_width") {
        board.rules.min_track_width = Some(w);
    }
    if let Some(c) = pos_mm("min_copper_edge_clearance") {
        board.rules.edge_clearance = c;
    }
    if let Some(h) = pos_mm("min_hole_clearance") {
        board.rules.hole_clearance = h;
    }
    if let Some(h) = pos_mm("min_hole_to_hole") {
        board.rules.hole_to_hole = h;
    }
    if let Some(a) = pos_mm("min_via_annular_width") {
        board.rules.min_annular_ring = a;
    }
    Ok(())
}

/// Apply the net classes of a KiCad project file (`.kicad_pro`, JSON; KiCad 6 and later keep them
/// there) onto a `board` read from the `.kicad_pcb`: the `Default` class becomes the rules of
/// the board, other classes those of their nets. No class goes below the board's minimum.
///
/// Not for a board from a DSN: that brings its classes itself, and they may have been edited.
pub fn apply_net_classes(board: &mut Board, src: &str) -> Result<(), IoError> {
    let doc: serde_json::Value = serde_json::from_str(src)?;
    let settings = &doc["net_settings"];
    let limits = &doc["board"]["design_settings"]["rules"];
    let length = |c: &serde_json::Value, key: &str, least: &str| -> Option<Nm> {
        let v = c[key].as_f64().filter(|v| v.is_finite() && *v > 0.0)?;
        Some(mm(v.max(limits[least].as_f64().unwrap_or(0.0))))
    };
    let mut classes: Vec<ProjectClass> = settings["classes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some(ProjectClass {
                name: c["name"].as_str()?,
                priority: c["priority"].as_i64().unwrap_or(0),
                clearance: length(c, "clearance", "min_clearance"),
                track_width: length(c, "track_width", "min_track_width"),
                via_diameter: length(c, "via_diameter", "min_via_diameter"),
                via_drill: length(c, "via_drill", "min_through_hole_diameter"),
            })
        })
        .collect();
    classes.sort_by_key(|c| c.priority);
    if let Some(c) = classes.iter().find(|c| c.name == "Default") {
        let r = &mut board.rules;
        r.clearance = c.clearance.unwrap_or(r.clearance);
        r.track_width = c.track_width.unwrap_or(r.track_width);
        r.via_diameter = c.via_diameter.unwrap_or(r.via_diameter);
        r.via_drill = c.via_drill.unwrap_or(r.via_drill);
    }
    let patterns: Vec<(&str, &str)> = settings["netclass_patterns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p["pattern"].as_str()?, p["netclass"].as_str()?)))
        .collect();
    let rules = board.rules.clone();
    for net in &mut board.nets {
        // One name, or a list of them.
        let given = &settings["netclass_assignments"][&net.name];
        let by_name = given.as_array().into_iter().flatten().chain([given]);
        let by_pattern = (patterns.iter())
            .filter(|(p, _)| matches(p.as_bytes(), net.name.as_bytes()))
            .map(|&(_, class)| class);
        let names: Vec<&str> = (by_name.filter_map(|n| n.as_str()))
            .chain(by_pattern)
            .collect();
        // Of several classes the first one that has the value.
        let own: Vec<&ProjectClass> = (classes.iter())
            .filter(|c| c.name != "Default" && names.contains(&c.name))
            .collect();
        let clearance = own.iter().find_map(|c| c.clearance);
        let track_width = own.iter().find_map(|c| c.track_width);
        let via = ViaSize {
            diameter: (own.iter().find_map(|c| c.via_diameter)).unwrap_or(rules.via_diameter),
            drill: (own.iter().find_map(|c| c.via_drill)).unwrap_or(rules.via_drill),
        };
        // Nets of no class keep what an old board file says.
        if !own.is_empty() {
            net.clearance = clearance.filter(|&c| c != rules.clearance);
            net.track_width = track_width.filter(|&w| w != rules.track_width);
            net.via = (via != rules.via()).then_some(via);
        }
    }
    Ok(())
}

/// A net class of a `.kicad_pro`.
struct ProjectClass<'a> {
    name: &'a str,
    /// The smaller one goes first.
    priority: i64,
    clearance: Option<Nm>,
    track_width: Option<Nm>,
    via_diameter: Option<Nm>,
    via_drill: Option<Nm>,
}

/// Does `name` match `pattern` with `*` (anything) and `?` (one character)?
fn matches(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern.split_first(), name.split_first()) {
        (None, None) => true,
        (Some((b'*', rest)), _) => {
            matches(rest, name) || (!name.is_empty() && matches(pattern, &name[1..]))
        }
        (Some((b'?', p)), Some((_, n))) => matches(p, n),
        (Some((a, p)), Some((b, n))) if a == b => matches(p, n),
        _ => false,
    }
}

/// Give the pads of `board`, read from a DSN, what only the `.kicad_pcb` it was exported from says
/// about them: their clearance and their drill. Pads are found by where they are. Returns how
/// many were found.
///
/// Copper that is drawn on the board or in footprints is added: a DSN does not have it.
///
/// Holes without copper get their real size: KiCad writes them to a DSN as keep-outs that already
/// contain the hole clearance, and a router would add its own to that.
pub fn add_pad_rules(board: &mut Board, kicad: &Board) -> usize {
    const NEAR: Nm = 2_000;
    let cell = |p: Point| (p.x.div_euclid(NEAR), p.y.div_euclid(NEAR));
    let mut at: HashMap<(Nm, Nm), Vec<&Pad>> = HashMap::new();
    for p in &kicad.pads {
        at.entry(cell(p.at)).or_default().push(p);
    }
    let mut found = 0;
    // Drawn copper is not in a DSN at all.
    let netless = board.pads.iter().filter(|p| p.net.is_none());
    let ours: std::collections::HashSet<_> = netless.map(|p| cell(p.at)).collect();
    let known = |p: &Pad| {
        let (x, y) = cell(p.at);
        (y - 1..=y + 1).any(|y| (x - 1..=x + 1).any(|x| ours.contains(&(x, y))))
    };
    let drawn = |p: &&Pad| p.name.is_none() && p.net.is_none() && p.drill.is_none() && !known(p);
    let drawn: Vec<Pad> = kicad.pads.iter().filter(drawn).cloned().collect();
    for pad in &mut board.pads {
        let (x, y) = cell(pad.at);
        let near = (y - 1..=y + 1)
            .flat_map(|y| (x - 1..=x + 1).map(move |x| (x, y)))
            .filter_map(|c| at.get(&c))
            .flatten()
            .find(|o| {
                (o.at.x - pad.at.x).abs() <= NEAR
                    && (o.at.y - pad.at.y).abs() <= NEAR
                    && o.layers.iter().any(|l| pad.layers.contains(l))
            });
        if let Some(o) = near {
            pad.clearance = o.clearance;
            pad.drill = o.drill;
            found += 1;
        }
    }
    let centre = |k: &Keepout| {
        let b = k.bbox()?;
        Some(Point::new((b.min.x + b.max.x) / 2, (b.min.y + b.max.y) / 2))
    };
    // Mounting holes with copper but without a net are keep-outs in a DSN, too.
    let mounting = |p: &&Pad| p.net.is_none() && p.drill.is_some();
    let mounting = kicad.pads.iter().filter(mounting).map(|p| Keepout {
        outline: vec![p.at],
        holes: Vec::new(),
        grow: p.max_reach(),
        layers: Vec::new(),
        tracks: true,
        vias: true,
        cutout: false,
        hole: Some(kicad.pad_clearance(p)),
    });
    let holes: Vec<_> = (kicad.keepouts.iter().filter(|k| k.hole.is_some()).cloned())
        .chain(mounting)
        .filter_map(|k| Some((centre(&k)?, k)))
        .collect();
    for k in board.keepouts.iter_mut().filter(|k| k.outline.len() == 1) {
        let at = k.outline[0];
        let near = |c: Point| (c.x - at.x).abs() <= NEAR && (c.y - at.y).abs() <= NEAR;
        if let Some((_, hole)) = holes.iter().find(|(c, _)| near(*c)) {
            (k.outline, k.grow, k.hole) = (hole.outline.clone(), hole.grow, hole.hole);
        }
    }
    board.pads.extend(drawn);
    found
}

/// Write routed `tracks` and `vias` into an existing `.kicad_pcb` source string, inserting
/// them right before the closing `)` of `(kicad_pcb …)` so footprints, zones, rules,
/// graphics, and pre-existing copper stay untouched.
///
/// Matches the input file's net encoding: numeric `(net <id>)` for KiCad 6–9 files that
/// carry a top-level `(net <id> "<name>")` table, and inline `(net "<name>")` for KiCad 10
/// files without one.
pub fn write_pcb(
    src: &str,
    board: &Board,
    tracks: &[Track],
    vias: &[Via],
) -> Result<String, IoError> {
    use std::fmt::Write;

    let root = sexpr::parse(src)?;
    if root.head() != Some("kicad_pcb") {
        return Err(bad("expected top-level (kicad_pcb ...)"));
    }
    let close = src
        .rfind(')')
        .ok_or_else(|| bad("missing closing ')' in .kicad_pcb"))?;

    let mut has_net_table = false;
    let mut name_to_id: HashMap<String, u32> = HashMap::new();
    for n in root.children("net") {
        has_net_table = true;
        if let (Some(id), Some(name)) = (n.atom(0).and_then(|s| s.parse::<u32>().ok()), n.atom(1))
            && !name.is_empty()
        {
            name_to_id.insert(name.to_string(), id);
        }
    }

    let format_net = |id: NetId| -> String {
        let name = board.net(id).map_or("", |n| n.name.as_str());
        if has_net_table {
            let raw = name_to_id.get(name).copied().unwrap_or(id.0);
            format!("(net {raw})")
        } else {
            format!("(net {})", quote_kicad(name))
        }
    };
    let layer_name = |l: LayerId| -> &str {
        board
            .layers
            .get(l.0 as usize)
            .map_or("F.Cu", |layer| layer.name.as_str())
    };

    let mut out = String::with_capacity(src.len() + (tracks.len() + vias.len()) * 160);
    out.push_str(&src[..close]);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    for (idx, t) in tracks.iter().enumerate() {
        if t.start == t.end {
            continue;
        }
        let uuid = deterministic_uuid(
            (idx as u64) << 1,
            t.start.x,
            t.start.y,
            t.end.x ^ ((t.layer.0 as i64) << 32),
            t.end.y ^ ((t.net.0 as i64) << 32),
        );
        let _ = write!(
            out,
            "\t(segment\n\t\t(start {} {})\n\t\t(end {} {})\n\t\t(width {})\n\t\t(layer {})\n\t\t{}\n\t\t(uuid \"{uuid}\")\n\t)\n",
            fmt_mm(t.start.x),
            fmt_mm(t.start.y),
            fmt_mm(t.end.x),
            fmt_mm(t.end.y),
            fmt_mm(t.width),
            quote_kicad(layer_name(t.layer)),
            format_net(t.net),
        );
    }
    for (idx, v) in vias.iter().enumerate() {
        let uuid = deterministic_uuid(
            ((idx as u64) << 1) | 1,
            v.at.x,
            v.at.y,
            v.diameter ^ ((v.from.0 as i64) << 32),
            v.drill ^ ((v.to.0 as i64) << 32) ^ ((v.net.0 as i64) << 40),
        );
        let _ = write!(
            out,
            "\t(via\n\t\t(at {} {})\n\t\t(size {})\n\t\t(drill {})\n\t\t(layers {} {})\n\t\t{}\n\t\t(uuid \"{uuid}\")\n\t)\n",
            fmt_mm(v.at.x),
            fmt_mm(v.at.y),
            fmt_mm(v.diameter),
            fmt_mm(v.drill),
            quote_kicad(layer_name(v.from)),
            quote_kicad(layer_name(v.to)),
            format_net(v.net),
        );
    }
    out.push_str(&src[close..]);
    Ok(out)
}

fn fmt_mm(v: Nm) -> String {
    let sign = if v < 0 { "-" } else { "" };
    let a = v.unsigned_abs();
    let whole = a / 1_000_000;
    let frac = a % 1_000_000;
    if frac == 0 {
        format!("{sign}{whole}")
    } else {
        let s = format!("{frac:06}");
        let s = s.trim_end_matches('0');
        format!("{sign}{whole}.{s}")
    }
}

fn quote_kicad(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn deterministic_uuid(seed: u64, a: i64, b: i64, c: i64, d: i64) -> String {
    fn mix(mut x: u64) -> u64 {
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }
    let hi = mix(seed ^ mix(a as u64).rotate_left(13) ^ mix(b as u64).rotate_left(29));
    let lo = mix(seed.wrapping_add(0x9e37_79b9_7f4a_7c15)
        ^ mix(c as u64).rotate_left(17)
        ^ mix(d as u64).rotate_left(41));
    // RFC 4122 version 4, variant 1.
    let hi = (hi & !0x0000_0000_0000_f000) | 0x0000_0000_0000_4000;
    let lo = (lo & !0xc000_0000_0000_0000) | 0x8000_0000_0000_0000;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        (hi >> 32) as u32,
        ((hi >> 16) & 0xffff) as u16,
        (hi & 0xffff) as u16,
        (lo >> 48) as u16,
        lo & 0x0000_ffff_ffff_ffff,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_PCB: &str = r#"
(kicad_pcb (version 20240108) (generator "pcbnew")
  (layers
    (0 "F.Cu" signal)
    (1 "In1.Cu" power)
    (31 "B.Cu" signal)
    (44 "Edge.Cuts" user)
  )
  (net 0 "")
  (net 1 "SIG")
  (net 2 "GND")
  (net_class "Default" ""
    (clearance 0.2)
    (trace_width 0.25)
    (via_dia 0.6)
    (via_drill 0.3)
  )
  (net_class "Power" ""
    (clearance 0.3)
    (trace_width 0.5)
    (via_dia 0.8)
    (via_drill 0.4)
    (add_net "GND")
  )
  (gr_line (start 0 0) (end 40 0) (layer "Edge.Cuts"))
  (gr_line (start 40 0) (end 40 30) (layer "Edge.Cuts"))
  (gr_line (start 40 30) (end 0 30) (layer "Edge.Cuts"))
  (gr_line (start 0 30) (end 0 0) (layer "Edge.Cuts"))
  (gr_circle (center 35 25) (end 36.5 25) (layer "Edge.Cuts"))

  (footprint "R_0603" (layer "F.Cu") (at 10 10 90)
    (property "Reference" "R1" (at 0 0 0))
    (pad "1" smd roundrect (at -1 0 90) (size 0.8 1.0) (layers "F.Cu")
      (roundrect_rratio 0.25) (net 1 "SIG"))
    (pad "2" smd rect (at 1 0 90) (size 0.8 1.0) (layers "F.Cu") (net 2 "GND"))
  )
  (footprint "PinHeader" (layer "F.Cu") (at 25 10)
    (fp_text reference "J1" (at 0 0))
    (pad "1" thru_hole circle (at 0 0) (size 1.7 1.7) (drill 1.0) (layers "*.Cu") (net 1 "SIG"))
    (pad "2" thru_hole oval (at 2.54 0) (size 1.7 2.2) (drill 1.0) (layers "*.Cu") (net 2 "GND"))
    (pad "" np_thru_hole circle (at 0 5) (size 2.0 2.0) (drill 2.0) (layers "*.Cu"))
  )

  (segment (start 10 11) (end 15 11) (width 0.25) (layer "F.Cu") (net 1))
  (via (at 15 11) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (net 1))

  (zone (net 2) (net_name "GND") (layer "In1.Cu")
    (connect_pads (clearance 0.4))
    (fill yes (thermal_gap 0.35))
    (polygon (pts (xy 1 1) (xy 39 1) (xy 39 29) (xy 1 29)))
  )
  (zone (net 0) (net_name "") (layers "F.Cu" "B.Cu")
    (keepout (tracks not_allowed) (vias allowed) (copperpour allowed))
    (polygon (pts (xy 20 20) (xy 24 20) (xy 24 24) (xy 20 24)))
  )
)
"#;

    #[test]
    fn kicad_pcb_imports_layers_pads_outline_zones_and_copper() {
        let b = from_str(SAMPLE_PCB).unwrap();
        assert_eq!(b.layers.len(), 3);
        assert_eq!(b.layers[0].name, "F.Cu");
        assert_eq!(b.layers[1].name, "In1.Cu");
        assert_eq!(b.layers[1].kind, LayerKind::Plane);
        assert_eq!(b.layers[2].name, "B.Cu");

        // Rules and Power net class.
        assert_eq!(b.rules.track_width, mm(0.25));
        assert_eq!(b.rules.clearance, mm(0.2));
        assert_eq!(b.rules.plane_clearance, mm(0.4));
        assert_eq!(b.rules.thermal_gap, mm(0.35));
        let gnd = b.nets.iter().find(|n| n.name == "GND").unwrap();
        assert_eq!(gnd.track_width, Some(mm(0.5)));
        assert_eq!(gnd.clearance, Some(mm(0.3)));
        assert_eq!(
            gnd.via,
            Some(ViaSize {
                diameter: mm(0.8),
                drill: mm(0.4)
            })
        );

        // Outline 40 x 30 mm.
        assert_eq!(b.outline.width(), mm(40.0));
        assert_eq!(b.outline.height(), mm(30.0));
        assert_eq!(b.boundary.len(), 4);

        // R1 at (10, 10) rotated 90° CCW (Y-down): pad 1 at local (-1, 0) → (10, 11).
        let r1_1 = b
            .pads
            .iter()
            .find(|p| p.name.as_deref() == Some("R1-1"))
            .unwrap();
        assert_eq!(r1_1.at, Point::new(mm(10.0), mm(11.0)));
        assert_eq!(r1_1.layers, vec![LayerId(0)]);
        assert_eq!(
            r1_1.shape,
            PadShape::RoundRect {
                w: mm(1.0),
                h: mm(0.8),
                r: mm(0.2),
            }
        );

        // J1 THT pads span all 3 copper layers.
        let j1_1 = b
            .pads
            .iter()
            .find(|p| p.name.as_deref() == Some("J1-1"))
            .unwrap();
        assert_eq!(j1_1.layers, vec![LayerId(0), LayerId(1), LayerId(2)]);
        assert_eq!(j1_1.shape, PadShape::Circle { d: mm(1.7) });
        assert_eq!(j1_1.drill, Some(mm(1.0)));
        assert_eq!(r1_1.drill, None);

        // Pre-routed segment + via.
        assert_eq!(b.tracks.len(), 1);
        assert_eq!(b.vias.len(), 1);
        assert_eq!(b.vias[0].from, LayerId(0));
        assert_eq!(b.vias[0].to, LayerId(2));

        // 1 copper plane on In1.Cu.
        assert_eq!(b.planes.len(), 1);
        assert_eq!(b.planes[0].layer, LayerId(1));

        // 3 keep-outs: 1 track keepout zone + 1 Edge.Cuts hole + 1 NPTH hole.
        assert_eq!(b.keepouts.len(), 3);
        assert_eq!(b.keepouts.iter().filter(|k| k.cutout).count(), 1);
        assert_eq!(b.keepouts.iter().filter(|k| k.hole.is_some()).count(), 1);
        let track_ko = (b.keepouts.iter())
            .find(|k| !k.cutout && k.hole.is_none())
            .unwrap();
        assert!(track_ko.tracks && !track_ko.vias);
        assert_eq!(track_ko.layers, vec![LayerId(0), LayerId(2)]);
    }

    #[test]
    fn drills_round_slotted_and_offset() {
        let drill = |s: &str| drill_diameter(&sexpr::parse(s).unwrap());
        assert_eq!(drill("(drill 0.8)"), Some(mm(0.8)));
        assert_eq!(drill("(drill 1.0 (offset 0 0.5))"), Some(mm(1.0)));
        assert_eq!(drill("(drill oval 1.2 0.6)"), Some(mm(1.2)));
        assert_eq!(drill("(drill oval 0.9)"), Some(mm(0.9)));
        assert_eq!(drill("(drill 0)"), None);
    }

    #[test]
    fn kicad_pcb_with_gr_rect_and_arc_outline() {
        let src = r#"
(kicad_pcb (version 20240108)
  (layers (0 "F.Cu" signal) (31 "B.Cu" signal) (44 "Edge.Cuts" user))
  (net 0 "")
  (net 1 "A")
  (gr_line (start 0 5) (end 0 15) (layer "Edge.Cuts"))
  (gr_line (start 0 15) (end 20 15) (layer "Edge.Cuts"))
  (gr_line (start 20 15) (end 20 5) (layer "Edge.Cuts"))
  (gr_arc (start 20 5) (mid 10 0) (end 0 5) (layer "Edge.Cuts"))
  (footprint "D" (layer "F.Cu") (at 5 10)
    (property "Reference" "D1")
    (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net 1 "A"))
  )
)
"#;
        let b = from_str(src).unwrap();
        assert!(b.boundary.len() > 4, "arc was sampled into points");
        assert_eq!(b.outline.min.x, mm(0.0));
        assert_eq!(b.outline.max.x, mm(20.0));
        assert_eq!(b.outline.max.y, mm(15.0));
        assert!(b.outline.min.y <= mm(0.1));
    }

    #[test]
    fn write_pcb_roundtrips_kicad_6_9_numeric_nets() {
        let board = from_str(SAMPLE_PCB).unwrap();
        let new_tracks = vec![
            Track {
                start: Point::new(mm(15.0), mm(11.0)),
                end: Point::new(mm(30.0), mm(15.0)),
                width: mm(0.25),
                layer: LayerId(2),
                net: NetId(1),
            },
            // Zero-length track must be skipped.
            Track {
                start: Point::new(mm(1.0), mm(1.0)),
                end: Point::new(mm(1.0), mm(1.0)),
                width: mm(0.25),
                layer: LayerId(0),
                net: NetId(1),
            },
        ];
        let new_vias = vec![Via {
            at: Point::new(mm(20.5), mm(12.25)),
            diameter: mm(0.8),
            drill: mm(0.4),
            from: LayerId(0),
            to: LayerId(2),
            net: NetId(2),
        }];
        let out = write_pcb(SAMPLE_PCB, &board, &new_tracks, &new_vias).unwrap();
        assert!(out.contains("(net 1)"), "numeric net id expected:\n{out}");
        assert!(out.contains("(net 2)"), "numeric net id expected:\n{out}");

        let reloaded = from_str(&out).unwrap();
        // Original had 1 pre-routed track and 1 pre-routed via; we added 1 track + 1 via.
        assert_eq!(reloaded.tracks.len(), 2);
        assert_eq!(reloaded.vias.len(), 2);
        assert_eq!(reloaded.tracks[1], new_tracks[0]);
        assert_eq!(reloaded.vias[1], new_vias[0]);
    }

    #[test]
    fn write_pcb_roundtrips_kicad_10_inline_nets() {
        let src = r#"(kicad_pcb
	(version 20260206)
	(layers
		(0 "F.Cu" signal)
		(2 "B.Cu" signal)
		(25 "Edge.Cuts" user)
	)
	(gr_rect (start 0 0) (end 20 20) (layer "Edge.Cuts"))
	(footprint "R" (layer "F.Cu") (at 5 5)
		(pad "1" thru_hole circle (at 0 0) (size 1.6 1.6) (drill 0.8) (layers "*.Cu") (net "/SIG\"A\""))
		(pad "2" thru_hole circle (at 10 0) (size 1.6 1.6) (drill 0.8) (layers "*.Cu") (net "/SIG\"A\""))
	)
)
"#;
        let board = from_str(src).unwrap();
        let net = board.nets[0].id;
        let new_tracks = vec![Track {
            start: Point::new(mm(5.0), mm(5.0)),
            end: Point::new(mm(15.0), mm(5.0)),
            width: mm(0.2),
            layer: LayerId(0),
            net,
        }];
        let new_vias = vec![Via {
            at: Point::new(mm(10.0), mm(5.0)),
            diameter: mm(0.6),
            drill: mm(0.3),
            from: LayerId(0),
            to: LayerId(1),
            net,
        }];
        let out = write_pcb(src, &board, &new_tracks, &new_vias).unwrap();
        assert!(
            out.contains(r#"(net "/SIG\"A\"")"#),
            "escaped inline net name expected:\n{out}"
        );
        let reloaded = from_str(&out).unwrap();
        assert_eq!(reloaded.tracks, new_tracks);
        assert_eq!(reloaded.vias, new_vias);
    }

    #[test]
    fn apply_kicad_pro_reads_design_rules() {
        let mut board = Board::with_signal_layers(
            Rect::new(Point::new(0, 0), Point::new(mm(10.0), mm(10.0))),
            2,
        );
        let pro = r#"{
            "board": {
                "design_settings": {
                    "rules": {
                        "min_track_width": 0.127,
                        "min_copper_edge_clearance": 0.5,
                        "min_hole_clearance": 0.3,
                        "min_hole_to_hole": 0.35,
                        "min_via_annular_width": 0.125
                    }
                }
            }
        }"#;
        apply_kicad_pro(&mut board, pro).unwrap();
        assert_eq!(board.rules.min_track_width, Some(mm(0.127)));
        assert_eq!(board.rules.edge_clearance, mm(0.5));
        assert_eq!(board.rules.hole_clearance, mm(0.3));
        assert_eq!(board.rules.hole_to_hole, mm(0.35));
        assert_eq!(board.rules.min_annular_ring, mm(0.125));
    }

    /// Default class = rules of the board, not below its minimum; other classes by name or
    /// pattern, the first by priority that has the value.
    #[test]
    fn net_classes_of_the_project_file() {
        let outline = Rect::new(Point::new(0, 0), Point::new(mm(10.0), mm(10.0)));
        let mut b = Board::with_signal_layers(outline, 2);
        b.nets = (1..)
            .zip(["GND", "/bus/D0", "/bus/D1", "X"])
            .map(|(i, name)| Net::new(NetId(i), name))
            .collect();
        apply_net_classes(
            &mut b,
            r#"{
            "board": {"design_settings": {"rules": {"min_clearance": 0.15}}},
            "net_settings": {
                "classes": [
                    {"name": "Default", "priority": 2147483647, "clearance": 0.1,
                     "track_width": 0.25, "via_diameter": 0.7, "via_drill": 0.4},
                    {"name": "Bus", "priority": 1, "clearance": 0.3, "track_width": 0.12},
                    {"name": "Power", "priority": 0, "track_width": 0.5, "via_diameter": 0.9}
                ],
                "netclass_assignments": {"GND": "Power", "/bus/D1": ["Bus", "Power"]},
                "netclass_patterns": [{"netclass": "Bus", "pattern": "/bus/D?"},
                                      {"netclass": "Bus", "pattern": "*Z"}]
            }}"#,
        )
        .unwrap();
        assert_eq!(b.rules.clearance, mm(0.15));
        assert_eq!(b.rules.track_width, mm(0.25));
        let of = |n| (b.track_width_of(NetId(n)), b.clearance_of(NetId(n)));
        assert_eq!(of(1), (mm(0.5), mm(0.15)));
        assert_eq!(of(2), (mm(0.12), mm(0.3)));
        assert_eq!(of(3), (mm(0.5), mm(0.3)));
        assert_eq!(of(4), (mm(0.25), mm(0.15)));
        let wide = ViaSize {
            diameter: mm(0.9),
            drill: mm(0.4),
        };
        assert_eq!(
            (b.via_of(NetId(1)), b.via_of(NetId(2))),
            (wide, b.rules.via())
        );
    }

    /// A pad's own clearance goes before that of its footprint; the solder mask opening counts
    /// where there is one; a DSN's pads get both, and the drill, by position.
    #[test]
    fn room_that_pads_ask_for() {
        let src = r#"(kicad_pcb
            (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
            (setup (pad_to_mask_clearance 0.05))
            (footprint "a" (at 10 10) (clearance 0.4) (property "Reference" "U1")
                (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "A") (clearance 2.5))
                (pad "2" smd rect (at 3 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "B"))
                (pad "3" smd rect (at 6 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "C") (solder_mask_margin 1)))
            (footprint "b" (at 10 20) (property "Reference" "U2")
                (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "A"))
                (pad "2" thru_hole circle (at 3 0) (size 1 1) (drill 0.8) (layers "*.Cu") (net "B"))
                (pad "" np_thru_hole circle (at 6 0) (size 2 2) (drill 2) (layers "*.Cu"))
                (pad "" np_thru_hole oval (at 9 0 90) (size 2 1) (drill oval 2 1) (layers "*.Cu") (clearance 0.3)))
        )"#;
        let mut b = from_str(src).unwrap();
        let rooms: Vec<_> = b.pads.iter().map(|p| p.clearance).collect();
        let want = [Some(2.5), Some(0.4), Some(1.0), Some(0.05), None];
        assert_eq!(rooms, want.map(|c| c.map(mm)));

        let mut dsn = b.clone();
        for p in &mut dsn.pads {
            (p.clearance, p.drill, p.at.x) = (None, None, p.at.x + 900);
        }
        dsn.pads[0].at.x += mm(0.1);
        assert_eq!(add_pad_rules(&mut dsn, &b), 4);
        assert_eq!(dsn.pads[0].clearance, None);
        assert_eq!(dsn.pads[1].clearance, Some(mm(0.4)));
        assert_eq!(dsn.pads[4].drill, Some(mm(0.8)));
        // 0.25 mm to a hole with a ring of 0.1 mm.
        dsn.rules.hole_clearance = mm(0.25);
        dsn.rules.clearance = mm(0.1);
        assert_eq!(dsn.pad_clearance(&dsn.pads[4]), mm(0.15));

        // Tracks may come up to the hole clearance to a hole without copper, also when the DSN has it in
        // the size of the hole. A slot is as long as it is.
        dsn.keepouts.iter_mut().for_each(|k| {
            k.outline.truncate(1);
            (k.grow, k.hole) = (k.grow + mm(0.25), None);
        });
        dsn.keepouts[1].outline[0].y -= mm(0.5);
        add_pad_rules(&mut dsn, &b);
        b.rules = dsn.rules.clone();
        assert_eq!(dsn.keepouts, b.keepouts);
        let room = |k: &Keepout, x, y| {
            let p = Point::new(mm(x), mm(y));
            k.distance(p, p) as Nm - k.clearance(&b.rules)
        };
        assert_eq!(room(&b.keepouts[0], 16.0, 21.5), mm(0.25));
        // This one asks for more itself.
        assert_eq!(room(&b.keepouts[1], 19.0, 21.5), mm(0.2));
        assert_eq!(room(&b.keepouts[1], 20.0, 20.0), mm(0.2));
    }

    #[test]
    fn drawn_copper_is_in_the_way() {
        let src = r#"(kicad_pcb
            (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
            (gr_rect (start 0 0) (end 40 40) (layer "Edge.Cuts"))
            (gr_line (start 1 1) (end 5 1) (stroke (width 0.2) (type solid)) (layer "B.Cu"))
            (gr_text "70um" (at 30 30 90) (layer "F.Cu") (effects (font (size 1 1) (thickness 0.2))))
            (gr_text "not copper" (at 30 35) (layer "F.SilkS") (effects (font (size 1 1))))
            (footprint "antenna" (at 10 10 90) (property "Reference" "AE1")
                (fp_poly (pts (xy 0 0) (xy 5 0) (xy 5 1) (xy 0 1) (xy 0 0)) (stroke (width 0) (type solid)) (fill yes) (layer "F.Cu"))
                (fp_rect (start 0 -4) (end 2 -2) (stroke (width 0.1) (type solid)) (fill no) (layer "F.Cu"))
                (fp_line (start 0 0) (end 9 9) (stroke (width 0.1) (type solid)) (layer "F.SilkS"))
                (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net "RF"))
                (pad "2" smd custom (at 0 8) (size 0.5 0.5) (layers "F.Cu") (net "GND")
                    (primitives (gr_poly (pts (xy 0 0) (xy 3 0) (xy 3 1)) (width 0.1) (fill yes)))))
        )"#;
        let b = from_str(src).unwrap();
        let (named, drawn): (Vec<_>, Vec<_>) = b.pads.iter().partition(|p| p.name.is_some());
        assert_eq!(named.len(), 2);
        let near = |x, y, layer, net: Option<NetId>| {
            let p = Point::new(mm(x), mm(y));
            let on = drawn
                .iter()
                .filter(|d| d.layers == [LayerId(layer)] && d.net == net);
            on.map(|d| d.shape.distance(d.at, p))
                .fold(f64::INFINITY, f64::min) as Nm
        };
        // Turned by 90 degrees, the antenna goes up from its pad. A frame is empty inside.
        assert_eq!(near(10.5, 7.0, 0, None), 0);
        assert_eq!(near(12.0, 7.0, 0, None), mm(1.0));
        assert_eq!(near(7.0, 9.0, 0, None), mm(0.95));
        assert_eq!(near(3.0, 2.0, 1, None), mm(0.9));
        assert_eq!(near(30.0, 28.5, 0, None), 0);
        assert_eq!(near(30.0, 35.0, 0, None), mm(3.0));
        // The rest of a custom pad has its net.
        assert_eq!(near(20.0, 10.1, 0, named[1].net), 0);

        let mut dsn = b.clone();
        dsn.pads.retain(|p| p.name.is_some());
        assert_eq!(add_pad_rules(&mut dsn, &b), 2);
        assert_eq!(
            dsn.pads.len(),
            b.pads
                .iter()
                .filter(|p| p.name.is_some() || p.net.is_none())
                .count()
        );
        add_pad_rules(&mut dsn, &b);
        assert_eq!(dsn.pads.len(), b.pads.len() - 1);
    }

    /// Two boards in one file: one with a round side and a hole in it, one with a curved side.
    #[test]
    fn panels_and_curves_on_the_edge() {
        let src = r#"(kicad_pcb
            (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (25 "Edge.Cuts" user))
            (gr_line (start 0 0) (end 20 0) (layer "Edge.Cuts"))
            (gr_line (start 20 0) (end 20 20) (layer "Edge.Cuts"))
            (gr_line (start 20 20) (end 0 20) (layer "Edge.Cuts"))
            (gr_line (start 0 20) (end 0 0) (layer "Edge.Cuts"))
            (gr_circle (center 10 10) (end 12 10) (layer "Edge.Cuts"))
            (gr_line (start 30 0) (end 40 0) (layer "Edge.Cuts"))
            (gr_line (start 40 0) (end 40 10) (layer "Edge.Cuts"))
            (gr_line (start 40 10) (end 30 10) (layer "Edge.Cuts"))
            (gr_curve (pts (xy 30 10) (xy 26 10) (xy 26 0) (xy 30 0)) (layer "Edge.Cuts"))
        )"#;
        let b = from_str(src).unwrap();
        assert_eq!(
            b.outline,
            Rect::new(Point::new(0, 0), Point::new(mm(40.0), mm(20.0)))
        );
        assert_eq!((b.boundary.len(), b.extra_boundaries.len()), (4, 1));
        assert_eq!(b.keepouts.iter().filter(|k| k.cutout).count(), 1);
        let left = b.extra_boundaries[0].iter().map(|p| p.x).min();
        assert_eq!(left, Some(mm(27.0)), "the middle of the curve");
    }

    /// A rule area around the board with a window in it, with a round corner; a hole in a ring of copper.
    #[test]
    fn areas_with_windows_and_rings_without_a_net() {
        let src = r#"(kicad_pcb
            (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
            (gr_rect (start 0 0) (end 40 40) (layer "Edge.Cuts"))
            (zone (layers "F.Cu") (keepout (tracks not_allowed) (vias not_allowed) (copperpour allowed))
                (polygon (pts (arc (start 0 10) (mid 2.929 2.929) (end 10 0)) (xy 40 0) (xy 40 40) (xy 0 40)))
                (polygon (pts (xy 5 5) (xy 35 5) (xy 35 35) (xy 5 35))))
            (footprint "holder" (at 20 20)
                (pad "" np_thru_hole circle (at 0 0) (size 3 3) (drill 2) (layers "*.Cu"))
                (pad "" np_thru_hole circle (at 9 0) (size 2 2) (drill 2) (layers "*.Cu")))
        )"#;
        let b = from_str(src).unwrap();
        let area = &b.keepouts[2];
        let room = |x, y| area.distance(Point::new(mm(x), mm(y)), Point::new(mm(x), mm(y)));
        assert_eq!(room(20.0, 20.0), mm(15.0) as f64);
        assert_eq!(room(2.0, 20.0), 0.0);
        assert!(room(1.0, 1.0) > 0.0, "outside the round corner");
        assert_eq!(b.pads.len(), 1);
        assert_eq!(b.pads[0].shape, PadShape::Circle { d: mm(3.0) });
        assert_eq!((b.pads[0].layers.len(), b.pads[0].net), (2, None));
    }

    #[test]
    fn apply_kicad_pro_ignores_zero_or_missing_rules() {
        let mut board = Board::with_signal_layers(
            Rect::new(Point::new(0, 0), Point::new(mm(10.0), mm(10.0))),
            2,
        );
        let orig = board.rules.clone();
        apply_kicad_pro(
            &mut board,
            r#"{"board":{"design_settings":{"rules":{"min_track_width":0.0}}}}"#,
        )
        .unwrap();
        assert_eq!(board.rules, orig);
        apply_kicad_pro(&mut board, "{}").unwrap();
        assert_eq!(board.rules, orig);
    }

    /// Turned by an odd angle and off the hole: KiCad's angles are counter-clockwise, y is down.
    #[test]
    fn odd_pads_keep_their_outline() {
        let o = Point::new(0, 0);
        let far = |s: &PadShape, x: f64, y: f64| s.distance(o, Point::new(mm(x), mm(y))) / 1e6;
        let turned = pad_shape("rect", (2.0, 0.4), 0.25, 45.0, (0.0, 0.0));
        assert!(far(&turned, 0.7, -0.7) < 1e-5);
        assert!(far(&turned, 0.7, 0.7) > 0.7);
        let oval = pad_shape("oval", (2.0, 1.0), 0.25, 90.0, (0.5, 0.0));
        assert!(far(&oval, 0.0, -1.5) < 1e-5);
        assert!((far(&oval, 0.0, 1.0) - 0.5).abs() < 1e-5);
    }
}
