//! Specctra DSN (design in) and SES (session out), the autorouter exchange format used by
//! KiCad ⇄ Freerouting. Sigil reads the same `.dsn` Freerouting gets and writes an `.ses`
//! KiCad can import, so it is a drop-in replacement.
//!
//! Coordinates: DSN is y-up in `unit`s (usually µm); Sigil is y-down in nm. Conversion:
//! `x_nm = x * unit_nm`, `y_nm = -y * unit_nm`.
//!
//! Pad shapes are reduced to a centred circle, or a symmetric bounding box with a corner
//! radius when the shape is (within 2% of area) an axis-aligned rounded rectangle or oval;
//! other shapes keep their outline as a polygon if the pin lies in it (ADR-0020), else they
//! become the plain bounding box — conservative for obstacles.

use std::collections::HashMap;

use sigil_core::{
    Board, DesignRules, EasyEda, Keepout, Layer, LayerId, LayerKind, Net, NetId, Nm, Pad, PadShape,
    Plane, Point, Rect, Track, Via, ViaSize,
};

use crate::{
    IoError,
    sexpr::{self, Sexpr},
};

fn bad(msg: impl Into<String>) -> IoError {
    IoError::Parse {
        line: 0,
        col: 0,
        msg: msg.into(),
    }
}

fn unit_nm(unit: &str) -> Option<f64> {
    Some(match unit.to_ascii_lowercase().as_str() {
        "um" => 1e3,
        "mm" => 1e6,
        "cm" => 1e7,
        "mil" => 25_400.0,
        "inch" => 25_400_000.0,
        _ => return None,
    })
}

/// EasyEDA says `mil` in its files but counts in its own unit, 10 mil: a via is "2.4" wide, a
/// board "325". It reads sessions the same way.
const EASYEDA_UNITS_PER_MIL: f64 = 10.0;

fn num(s: Option<&str>) -> Result<f64, IoError> {
    let s = s.ok_or_else(|| bad("missing number"))?;
    s.parse().map_err(|_| bad(format!("not a number: {s}")))
}

fn nums(args: &[Sexpr]) -> Result<Vec<f64>, IoError> {
    args.iter()
        .map_while(Sexpr::as_atom)
        .map(|a| num(Some(a)))
        .collect()
}

/// Coordinate frame: DSN units → nm, y flipped.
#[derive(Clone, Copy)]
struct Frame {
    nm: f64,
}

impl Frame {
    fn len(&self, v: f64) -> Nm {
        (v * self.nm).round() as Nm
    }
    fn pt(&self, x: f64, y: f64) -> Point {
        Point::new(self.len(x), -self.len(y))
    }
}

/// A padstack shape in local DSN units.
#[derive(Debug, Clone)]
enum Geom {
    Circle {
        d: f64,
        cx: f64,
        cy: f64,
    },
    /// Outline points, grown by `grow` (half the path width).
    Points {
        pts: Vec<(f64, f64)>,
        grow: f64,
    },
}

#[derive(Debug, Clone, Default)]
struct Padstack {
    /// (layer name, shape)
    shapes: Vec<(String, Geom)>,
}

#[derive(Debug, Clone)]
struct ImagePin {
    padstack: String,
    rotate: f64,
    id: String,
    x: f64,
    y: f64,
}

fn parse_geom(shape: &Sexpr) -> Result<Option<(String, Geom)>, IoError> {
    let layer = shape.atom(0).unwrap_or_default().to_string();
    let v = nums(&shape.args()[1.min(shape.args().len())..])?;
    let g = match shape.head() {
        Some("circle") => Geom::Circle {
            d: *v.first().ok_or_else(|| bad("circle without diameter"))?,
            cx: v.get(1).copied().unwrap_or(0.0),
            cy: v.get(2).copied().unwrap_or(0.0),
        },
        Some("rect") if v.len() >= 4 => Geom::Points {
            pts: vec![(v[0], v[1]), (v[2], v[1]), (v[2], v[3]), (v[0], v[3])],
            grow: 0.0,
        },
        Some("polygon") | Some("path") if v.len() >= 3 => Geom::Points {
            pts: v[1..].chunks_exact(2).map(|c| (c[0], c[1])).collect(),
            grow: v[0] / 2.0,
        },
        _ => return Ok(None),
    };
    Ok(Some((layer, g)))
}

fn rot(p: (f64, f64), deg: f64) -> (f64, f64) {
    if deg == 0.0 {
        return p;
    }
    let (s, c) = deg.to_radians().sin_cos();
    (p.0 * c - p.1 * s, p.0 * s + p.1 * c)
}

struct Ctx {
    frame: Frame,
    layers: HashMap<String, u8>,
    n_layers: u8,
    /// `(diameter, drill)` of the round padstacks, by name.
    vias: HashMap<String, (Nm, Option<Nm>)>,
}

/// Sizes of the round padstacks in a `(library …)` / `(library_out …)`.
fn via_sizes(library: Option<&Sexpr>, f: Frame) -> HashMap<String, (Nm, Option<Nm>)> {
    library
        .into_iter()
        .flat_map(|l| l.children("padstack"))
        .filter_map(|ps| {
            let name = ps.atom(0)?;
            let d = ps
                .children("shape")
                .filter_map(|s| s.child("circle"))
                .filter_map(|c| c.atom(1)?.parse::<f64>().ok())
                .reduce(f64::max)?;
            Some((name.to_string(), (f.len(d), via_drill_from_name(name))))
        })
        .collect()
}

impl Ctx {
    fn layer(&self, name: &str) -> Option<LayerId> {
        self.layers.get(name).map(|&i| LayerId(i))
    }
}

/// Parse a `.dsn` into a [`Board`] (pads, nets, rules, outline, pre-routed wiring).
pub fn dsn_from_str(src: &str) -> Result<Board, IoError> {
    let root = sexpr::parse(src)?;
    // Keywords are not case-sensitive. EasyEDA (Standard and Pro) writes this one in capitals.
    let easyeda = root.head() == Some("PCB");
    if !root.head().is_some_and(|h| h.eq_ignore_ascii_case("pcb")) {
        return Err(bad("not a Specctra DSN file (expected `(pcb ...)`)"));
    }
    let unit = root
        .child("unit")
        .or_else(|| root.child("resolution"))
        .and_then(|u| u.atom(0))
        .unwrap_or("um");
    let mut nm = unit_nm(unit).ok_or_else(|| bad(format!("unknown unit {unit}")))?;
    if easyeda && unit.eq_ignore_ascii_case("mil") {
        tracing::info!("EasyEDA file: lengths are in units of 10 mil");
        nm *= EASYEDA_UNITS_PER_MIL;
    }
    let frame = Frame { nm };

    let structure = root
        .child("structure")
        .ok_or_else(|| bad("missing (structure)"))?;

    // Layers, in file order.
    let mut board = Board {
        name: root
            .atom(0)
            .unwrap_or("board")
            .rsplit('/')
            .next()
            .unwrap_or("board")
            .to_string(),
        ..Default::default()
    };
    for (i, l) in structure.children("layer").enumerate() {
        let name = l.atom(0).ok_or_else(|| bad("layer without name"))?;
        let kind = match l.child("type").and_then(|t| t.atom(0)) {
            Some("power") => LayerKind::Plane,
            _ => LayerKind::Signal,
        };
        board.layers.push(Layer {
            id: LayerId(i as u8),
            name: name.to_string(),
            kind,
        });
    }
    if board.layers.is_empty() {
        return Err(bad("no layers"));
    }
    let ctx = Ctx {
        frame,
        layers: board
            .layers
            .iter()
            .map(|l| (l.name.clone(), l.id.0))
            .collect(),
        n_layers: board.layers.len() as u8,
        vias: via_sizes(root.child("library"), frame),
    };

    // Board edge (one or more polygons; panels can have several `(boundary ...)` entries
    // or multiple shapes inside one `(boundary ...)`).
    let mut boundaries: Vec<Vec<Point>> = Vec::new();
    for bnode in structure.children("boundary") {
        for b in bnode.args() {
            let v = nums(&b.args()[1.min(b.args().len())..])?;
            let mut poly = match b.head() {
                Some("path") | Some("polygon") => v
                    .get(1..)
                    .unwrap_or(&[])
                    .chunks_exact(2)
                    .map(|c| frame.pt(c[0], c[1]))
                    .collect(),
                Some("rect") if v.len() >= 4 => vec![
                    frame.pt(v[0], v[1]),
                    frame.pt(v[2], v[1]),
                    frame.pt(v[2], v[3]),
                    frame.pt(v[0], v[3]),
                ],
                _ => Vec::new(),
            };
            if poly.first() == poly.last() {
                poly.pop();
            }
            if poly.len() >= 3 {
                boundaries.push(poly);
            }
        }
    }
    if boundaries.is_empty() {
        return Err(bad("missing or unsupported (boundary)"));
    }
    let all_pts: Vec<Point> = boundaries.iter().flatten().copied().collect();
    board.outline = bbox(&all_pts);
    let mut it = boundaries.into_iter();
    board.boundary = it.next().unwrap();
    board.extra_boundaries = it.collect();

    // Library: padstacks + images.
    let library = root
        .child("library")
        .ok_or_else(|| bad("missing (library)"))?;
    let mut padstacks: HashMap<&str, Padstack> = HashMap::new();
    for ps in library.children("padstack") {
        let mut stack = Padstack::default();
        for shape in ps.children("shape") {
            if let Some(g) = shape.args().first().map(parse_geom).transpose()?.flatten() {
                stack.shapes.push(g);
            }
        }
        padstacks.insert(ps.atom(0).unwrap_or_default(), stack);
    }
    let mut images: HashMap<&str, Vec<ImagePin>> = HashMap::new();
    let mut image_keepouts: HashMap<&str, Vec<LocalKeepout>> = HashMap::new();
    for img in library.children("image") {
        let mut pins = Vec::new();
        for pin in img.children("pin") {
            let mut rotate = 0.0;
            let mut atoms = Vec::new();
            for a in pin.args() {
                match a {
                    Sexpr::Atom(s) => atoms.push(s.as_str()),
                    l if l.head() == Some("rotate") => rotate = num(l.atom(0))?,
                    _ => {}
                }
            }
            let [padstack, id, x, y] = atoms[..] else {
                return Err(bad(format!("malformed pin in image {:?}", img.atom(0))));
            };
            pins.push(ImagePin {
                padstack: padstack.to_string(),
                rotate,
                id: id.to_string(),
                x: num(Some(x))?,
                y: num(Some(y))?,
            });
        }
        images.insert(img.atom(0).unwrap_or_default(), pins);
        image_keepouts.insert(img.atom(0).unwrap_or_default(), read_keepouts(img)?);
    }

    let kicad = root
        .child("parser")
        .and_then(|p| p.child("host_cad")?.atom(0))
        .is_some_and(|host| host.starts_with("KiCad"));
    for k in read_keepouts(structure)? {
        // KiCad writes a hole in the board's outline as a polygon on `signal`, and its
        // keep-out areas on copper layers by name.
        let cutout = kicad && k.layer == "signal" && k.outline.len() > 2;
        board.keepouts.push(Keepout {
            cutout,
            ..k.place(&ctx, (0.0, 0.0), false, 0.0)
        });
    }

    // Rules.
    let mut rules = DesignRules::default();
    for r in structure.children("rule") {
        apply_rule(r, frame, &mut rules.track_width, &mut rules.clearance)?;
    }
    if let Some(via_name) = structure.child("via").and_then(|v| v.atom(0)) {
        if let Some(d) = padstacks.get(via_name).and_then(max_circle) {
            rules.via_diameter = frame.len(d);
            rules.via_drill = via_drill_from_name(via_name).unwrap_or(rules.via_diameter / 2);
        }
    }
    board.rules = rules;
    if easyeda {
        let names = structure.children("via").flat_map(|v| v.atoms());
        let vias = names.filter_map(|name| {
            let &(diameter, drill) = ctx.vias.get(name)?;
            let drill = drill.unwrap_or(diameter / 2);
            Some((name.to_string(), ViaSize { diameter, drill }))
        });
        board.easyeda = Some(EasyEda {
            vias: vias.collect(),
        });
    }

    // Placement → pads.
    let mut pad_by_name: HashMap<String, usize> = HashMap::new();
    if let Some(placement) = root.child("placement") {
        for comp in placement.children("component") {
            let image = comp.atom(0).unwrap_or_default();
            let Some(pins) = images.get(image) else {
                return Err(bad(format!("component uses unknown image {image}")));
            };
            for place in comp.children("place") {
                let refdes = place.atom(0).unwrap_or_default();
                let (px, py) = (num(place.atom(1))?, num(place.atom(2))?);
                let back = place.atom(3) == Some("back");
                let angle = place
                    .atom(4)
                    .map(|a| num(Some(a)))
                    .transpose()?
                    .unwrap_or(0.0);
                for pin in pins {
                    let stack = padstacks
                        .get(pin.padstack.as_str())
                        .cloned()
                        .unwrap_or_default();
                    let pad = make_pad(&ctx, pin, &stack, (px, py), back, angle, refdes);
                    pad_by_name.insert(format!("{refdes}-{}", pin.id), board.pads.len());
                    board.pads.push(pad);
                }
                // Footprint keep-outs, e.g. non-plated holes.
                for k in &image_keepouts[image] {
                    board.keepouts.push(k.place(&ctx, (px, py), back, angle));
                }
            }
        }
    }

    // Network: nets, then classes.
    let mut net_by_name: HashMap<String, NetId> = HashMap::new();
    if let Some(network) = root.child("network") {
        for (i, n) in network.children("net").enumerate() {
            let id = NetId(i as u32 + 1);
            let name = n.atom(0).unwrap_or_default().to_string();
            for pin in n.children("pins").flat_map(|p| p.atoms()) {
                if let Some(&k) = pad_by_name.get(pin) {
                    board.pads[k].net = Some(id);
                } else {
                    tracing::warn!(net = name, pin, "pin of a net not found on the board");
                }
            }
            net_by_name.insert(name.clone(), id);
            board.nets.push(Net::new(id, name));
        }
        for class in network.children("class") {
            let (mut w, mut c) = (Nm::MIN, Nm::MIN);
            for r in class.children("rule") {
                apply_rule(r, frame, &mut w, &mut c)?;
            }
            // The first via of the class, as for the board.
            let via = class
                .children("circuit")
                .find_map(|c| c.child("use_via")?.atom(0))
                .and_then(|name| {
                    let &(diameter, drill) = ctx.vias.get(name)?;
                    let drill = drill.unwrap_or(diameter / 2);
                    Some(ViaSize { diameter, drill })
                });
            for name in class.atoms().skip(1) {
                if let Some(net) = net_by_name
                    .get(name)
                    .and_then(|id| board.nets.get_mut(id.0 as usize - 1))
                {
                    net.track_width = (w != Nm::MIN && w != board.rules.track_width).then_some(w);
                    net.clearance = (c != Nm::MIN && c != board.rules.clearance).then_some(c);
                    net.via = via.filter(|&v| v != board.rules.via());
                }
            }
        }
    }

    read_planes(structure, &ctx, &mut net_by_name, &mut board)?;
    // In KiCad the type of a layer is only a label. An outer layer has pads that can be
    // left only with tracks on it, so without a plane there it is no plane layer. An inner
    // one stays closed: its zones may be missing in the file.
    let outer = [0, board.layers.len() - 1];
    for i in outer {
        let layer = &mut board.layers[i];
        if !board.planes.iter().any(|p| p.layer == layer.id) {
            layer.kind = LayerKind::Signal;
        }
    }

    // Pre-routed copper.
    if let Some(wiring) = root.child("wiring") {
        // Copper of no (known) net cannot be a track in the model, but it is in the way.
        let nobody = NetId(0);
        for item in wiring.args() {
            let net = item
                .child("net")
                .and_then(|n| n.atom(0))
                .and_then(|n| net_by_name.get(n))
                .unwrap_or(&nobody);
            read_route_item(item, *net, &ctx, ctx.frame, &mut board)?;
        }
        let Board {
            tracks,
            vias,
            keepouts,
            ..
        } = &mut board;
        let obstacle = |outline, width, layers| Keepout {
            outline,
            holes: Vec::new(),
            grow: width / 2,
            layers,
            tracks: true,
            vias: true,
            cutout: false,
            hole: None,
        };
        tracks.retain(|t| {
            if t.net == nobody {
                keepouts.push(obstacle(vec![t.start, t.end], t.width, vec![t.layer]));
            }
            t.net != nobody
        });
        vias.retain(|v| {
            if v.net == nobody {
                keepouts.push(obstacle(vec![v.at], v.diameter, Vec::new()));
            }
            v.net != nobody
        });
    }
    Ok(board)
}

/// `(plane NET (polygon LAYER 0 x y …) (window (polygon …))…)`: KiCad writes every copper
/// zone this way, on power and on signal layers.
fn read_planes(
    structure: &Sexpr,
    ctx: &Ctx,
    net_by_name: &mut HashMap<String, NetId>,
    board: &mut Board,
) -> Result<(), IoError> {
    let ring = |pts: &[(f64, f64)]| -> Vec<Point> {
        let mut ring: Vec<Point> = pts.iter().map(|&(x, y)| ctx.frame.pt(x, y)).collect();
        if ring.first() == ring.last() {
            ring.pop();
        }
        ring
    };
    for plane in structure.children("plane") {
        let name = plane.atom(0).unwrap_or_default();
        let shape = plane.args().iter().find(|s| {
            matches!(
                s.head(),
                Some("polygon" | "rect" | "path" | "circle" | "qarc")
            )
        });
        let geom = shape.map(parse_geom).transpose()?.flatten();
        let Some((layer, Geom::Points { pts, .. })) = geom else {
            // Without its plane the net is routed with tracks: worse, not wrong.
            tracing::warn!(net = name, "plane without a polygon ignored");
            continue;
        };
        let Some(layer) = ctx.layer(&layer) else {
            tracing::warn!(net = name, layer, "plane on an unknown layer ignored");
            continue;
        };
        let mut holes = Vec::new();
        for shape in plane.children("window").filter_map(|w| w.args().first()) {
            if let Some((_, Geom::Points { pts, .. })) = parse_geom(shape)? {
                holes.push(ring(&pts));
            }
        }
        // A net without pins is not in `(network …)`, but its copper is in the way of
        // the other planes on the layer.
        let net = *net_by_name.entry(name.to_string()).or_insert_with(|| {
            let id = NetId(board.nets.len() as u32 + 1);
            board.nets.push(Net::new(id, name));
            id
        });
        board.planes.push(Plane {
            net,
            layer,
            outline: ring(&pts),
            holes,
        });
    }
    Ok(())
}

/// A keep-out in the coordinates of its image (or of the board, in `(structure …)`).
struct LocalKeepout {
    /// Layer name as written: a copper layer, or `signal` / `pcb` for all of them.
    layer: String,
    outline: Vec<(f64, f64)>,
    holes: Vec<Vec<(f64, f64)>>,
    grow: f64,
    tracks: bool,
    vias: bool,
}

impl LocalKeepout {
    /// On the board, for a component placed at `at` (see [`make_pad`]).
    fn place(&self, ctx: &Ctx, at: (f64, f64), back: bool, angle: f64) -> Keepout {
        let ring = |pts: &[(f64, f64)]| -> Vec<Point> {
            pts.iter()
                .map(|&(x, y)| {
                    let q = rot((if back { -x } else { x }, y), angle);
                    ctx.frame.pt(at.0 + q.0, at.1 + q.1)
                })
                .collect()
        };
        Keepout {
            outline: ring(&self.outline),
            holes: self.holes.iter().map(|h| ring(h)).collect(),
            grow: ctx.frame.len(self.grow),
            layers: match ctx.layer(&self.layer) {
                Some(l) if back => vec![LayerId(ctx.n_layers - 1 - l.0)],
                Some(l) => vec![l],
                None => Vec::new(),
            },
            tracks: self.tracks,
            vias: self.vias,
            cutout: false,
            hole: None,
        }
    }
}

/// `(keepout NAME SHAPE (window SHAPE)…)`, `(via_keepout …)` and `(wire_keepout …)` in an
/// image or the structure. `place_keepout` is about components, not routing.
fn read_keepouts(parent: &Sexpr) -> Result<Vec<LocalKeepout>, IoError> {
    let mut out = Vec::new();
    for k in parent.args() {
        let (tracks, vias) = match k.head() {
            Some("keepout") => (true, true),
            Some("wire_keepout") => (true, false),
            Some("via_keepout") => (false, true),
            _ => continue,
        };
        let mut holes = Vec::new();
        for shape in k.children("window").filter_map(|w| w.args().first()) {
            if let Some((_, Geom::Points { pts, .. })) = parse_geom(shape)? {
                holes.push(pts);
            }
        }
        let shapes = k.args().iter().filter(|s| {
            matches!(
                s.head(),
                Some("circle" | "rect" | "polygon" | "path" | "qarc")
            )
        });
        let mut found = false;
        for shape in shapes {
            found = true;
            // Dropping a keep-out silently would give a board that looks fine and is not.
            let (layer, geom) = parse_geom(shape)?.ok_or_else(|| {
                bad(format!(
                    "unsupported keep-out shape ({} …)",
                    shape.head().unwrap_or_default()
                ))
            })?;
            let mut add = |outline, grow| {
                out.push(LocalKeepout {
                    layer: layer.clone(),
                    outline,
                    holes: holes.clone(),
                    grow,
                    tracks,
                    vias,
                })
            };
            match geom {
                Geom::Circle { d, cx, cy } => add(vec![(cx, cy)], d / 2.0),
                // A path is a line drawn with a round aperture, not an area.
                Geom::Points { pts, grow } if shape.head() == Some("path") && pts.len() > 2 => {
                    for s in pts.windows(2) {
                        add(s.to_vec(), grow);
                    }
                }
                Geom::Points { pts, grow } => add(pts, grow),
            }
        }
        if !found {
            return Err(bad("keep-out without a shape"));
        }
    }
    Ok(out)
}

fn apply_rule(r: &Sexpr, f: Frame, width: &mut Nm, clearance: &mut Nm) -> Result<(), IoError> {
    if let Some(w) = r.child("width") {
        *width = f.len(num(w.atom(0))?);
    }
    // Plain `(clearance N)`; typed ones like `(clearance 50 (type smd_smd))` are ignored for now.
    // `clear` is the short form, used by EasyEDA.
    let mut all = r.children("clearance").chain(r.children("clear"));
    if let Some(c) = all.find(|c| c.child("type").is_none()) {
        *clearance = f.len(num(c.atom(0))?);
    }
    Ok(())
}

fn max_circle(ps: &Padstack) -> Option<f64> {
    ps.shapes
        .iter()
        .filter_map(|(_, g)| match g {
            Geom::Circle { d, .. } => Some(*d),
            _ => None,
        })
        .reduce(f64::max)
}

/// `Via[0-1]_600:300_um` → drill 300 µm.
fn via_drill_from_name(name: &str) -> Option<Nm> {
    let rest = name.rsplit_once(':')?.1;
    let (v, unit) = rest.split_once('_')?;
    Some((v.parse::<f64>().ok()? * unit_nm(unit)?).round() as Nm)
}

fn make_pad(
    ctx: &Ctx,
    pin: &ImagePin,
    stack: &Padstack,
    place: (f64, f64),
    back: bool,
    angle: f64,
    refdes: &str,
) -> Pad {
    // Local → board: (pin rotation) → mirror if back → component rotation → translate.
    let to_world_offset = |p: (f64, f64)| {
        let mut q = rot(p, pin.rotate);
        if back {
            q.0 = -q.0;
        }
        rot(q, angle)
    };
    let mut pos = (pin.x, pin.y);
    if back {
        pos.0 = -pos.0;
    }
    let pos = rot(pos, angle);
    let at = ctx.frame.pt(place.0 + pos.0, place.1 + pos.1);

    let mut layers: Vec<LayerId> = Vec::new();
    let (mut ext_x, mut ext_y) = (0.0f64, 0.0f64);
    let mut circle_d: Option<f64> = None;
    let mut all_circles = true;
    // World-space outlines of the non-circle shapes, for the corner-radius check.
    let mut outlines: Vec<(Vec<(f64, f64)>, f64)> = Vec::new();
    for (layer, g) in &stack.shapes {
        match ctx.layer(layer) {
            Some(l) => {
                let l = if back {
                    LayerId(ctx.n_layers - 1 - l.0)
                } else {
                    l
                };
                if !layers.contains(&l) {
                    layers.push(l);
                }
            }
            // Unknown layer name (e.g. "signal") → every copper layer.
            None => layers = (0..ctx.n_layers).map(LayerId).collect(),
        }
        match g {
            Geom::Circle { d, cx, cy } => {
                let r = d / 2.0;
                if *cx == 0.0 && *cy == 0.0 {
                    circle_d = Some(circle_d.unwrap_or(0.0).max(*d));
                } else {
                    all_circles = false;
                    // An off-centre disc: give up on round corners.
                    outlines.push((Vec::new(), 0.0));
                }
                let c = to_world_offset((*cx, *cy));
                ext_x = ext_x.max(c.0.abs() + r);
                ext_y = ext_y.max(c.1.abs() + r);
            }
            Geom::Points { pts, grow } => {
                all_circles = false;
                let world: Vec<(f64, f64)> = pts.iter().map(|&p| to_world_offset(p)).collect();
                for q in &world {
                    ext_x = ext_x.max(q.0.abs() + grow);
                    ext_y = ext_y.max(q.1.abs() + grow);
                }
                outlines.push((world, *grow));
            }
        }
    }
    layers.sort();
    let shape = match circle_d {
        Some(d) if all_circles => PadShape::Circle {
            d: ctx.frame.len(d),
        },
        _ => {
            let (w, h) = (ctx.frame.len(2.0 * ext_x), ctx.frame.len(2.0 * ext_y));
            let r = outlines
                .iter()
                .map(|(pts, grow)| corner_radius(pts, *grow, ext_x, ext_y))
                .fold(f64::INFINITY, f64::min);
            let r = if r.is_finite() { ctx.frame.len(r) } else { 0 };
            if let Some((w, h, r)) = kicad_round_rect(&pin.padstack, (w, h)).filter(|_| r > 0) {
                PadShape::RoundRect { w, h, r }
            } else if r > 0 {
                PadShape::RoundRect {
                    w,
                    h,
                    r: r.min(w.min(h) / 2),
                }
            } else {
                exact_outline(ctx.frame, pin, stack, (ext_x, ext_y), to_world_offset)
                    .unwrap_or(PadShape::Rect { w, h })
            }
        }
    };
    Pad {
        name: Some(format!("{refdes}-{}", pin.id)),
        at,
        shape,
        layers,
        net: None,
        drill: None,
        clearance: None,
    }
}

/// The outline of a pad that is no rectangle centred on the pin with the half-extents `ext`:
/// off-centre, turned by odd angles or irregular. `None` if it is one, if its shape differs
/// between layers or if the pin is not on its copper, where tracks end.
fn exact_outline(
    f: Frame,
    pin: &ImagePin,
    stack: &Padstack,
    ext: (f64, f64),
    to_world_offset: impl Fn((f64, f64)) -> (f64, f64),
) -> Option<PadShape> {
    let outline = |g: &Geom| match g {
        Geom::Circle { d, cx, cy } => (vec![(*cx, *cy)], d / 2.0),
        Geom::Points { pts, grow } => (pts.clone(), *grow),
    };
    let mut all = stack.shapes.iter().map(|(_, g)| outline(g));
    let (mut pts, mut grow) = all.next()?;
    if pts.is_empty() || all.any(|o| o != (pts.clone(), grow)) {
        return None;
    }
    let (lo, hi) = pts.iter().fold(
        ((f64::MAX, f64::MAX), (f64::MIN, f64::MIN)),
        |(lo, hi), p| {
            (
                (lo.0.min(p.0), lo.1.min(p.1)),
                (hi.0.max(p.0), hi.1.max(p.1)),
            )
        },
    );
    // A rounded rectangle with the size that KiCad gives in the name, see there.
    let size = (f.len(hi.0 - lo.0), f.len(hi.1 - lo.1));
    if let Some((w, h, r)) = kicad_round_rect(&pin.padstack, size).filter(|_| grow == 0.0) {
        let (cx, cy) = ((lo.0 + hi.0) / 2.0, (lo.1 + hi.1) / 2.0);
        let half = |side: Nm| (side as f64 / 2.0 - r as f64) / f.nm;
        let (x, y) = (half(w), half(h));
        pts = [(-x, -y), (x, -y), (x, y), (-x, y)]
            .map(|p| (cx + p.0, cy + p.1))
            .to_vec();
        grow = r as f64 / f.nm;
    }
    let world: Vec<(f64, f64)> = pts.into_iter().map(to_world_offset).collect();
    let n = world.len();
    let corner = |p: &(f64, f64)| {
        let near = |a: f64, b: f64| (a.abs() - b).abs() <= 1e-6 * b;
        near(p.0, ext.0) && near(p.1, ext.1)
    };
    if n == 4 && grow == 0.0 && world.iter().all(corner) {
        return None;
    }
    let mut points: Vec<Point> = world.iter().map(|p| f.pt(p.0, p.1)).collect();
    points.dedup();
    if points.len() > 1 && points.first() == points.last() {
        points.pop();
    }
    let shape = PadShape::Polygon {
        points,
        grow: f.len(grow),
    };
    let origin = Point::new(0, 0);
    (shape.distance(origin, origin) == 0.0).then_some(shape)
}

/// The size and corner radius of a pad from the name that KiCad gives its padstack,
/// `RoundRect[T]Pad_250.000000x825.000000_62.738000_um_…` (width x height, radius). The
/// outline in the file, with the bounding box `bbox`, is up to some µm larger: its corners
/// are drawn with the radius in the name, 1 / cos 5° times the real one. That decides
/// whether a track fits in a row of pins without room to spare. `None` if the name is
/// another one or does not fit the outline.
fn kicad_round_rect(name: &str, bbox: (Nm, Nm)) -> Option<(Nm, Nm, Nm)> {
    let rest = name.strip_prefix("RoundRect[")?.split_once("]Pad_")?.1;
    let mut parts = rest.split('_');
    let (w, h) = parts.next()?.split_once('x')?;
    let (drawn, unit) = (parts.next()?, unit_nm(parts.next()?)?);
    let nm = |v: &str| Some(v.parse::<f64>().ok()? * unit);
    let (w, h, drawn) = (nm(w)?, nm(h)?, nm(drawn)?);
    let r = drawn * 5f64.to_radians().cos();
    let close = |a: f64, b: Nm| (a + 2.0 * (drawn - r) - b as f64).abs() <= 100.0;
    let (w, h) = if close(w, bbox.0) && close(h, bbox.1) {
        (w, h)
    } else if close(h, bbox.0) && close(w, bbox.1) {
        (h, w)
    } else {
        return None;
    };
    let r = r.min(w.min(h) / 2.0);
    Some((w.round() as Nm, h.round() as Nm, r.round() as Nm))
}

/// Corner radius of the rounded rectangle centred at the origin with half-extents
/// (`ex`, `ey`) that `pts` (grown by `grow`) matches within 2% of area; `0` if it does not
/// match (rotated, off-centre or irregular shapes keep their plain bounding box).
fn corner_radius(pts: &[(f64, f64)], grow: f64, ex: f64, ey: f64) -> f64 {
    let (r, area) = match pts.len() {
        // Path: a segment swept by a disc (KiCad ovals).
        1 | 2 if grow > 0.0 => {
            let (a, b) = (pts[0], pts[pts.len() - 1]);
            let len = (b.0 - a.0).hypot(b.1 - a.1);
            (grow, 2.0 * grow * len + std::f64::consts::PI * grow * grow)
        }
        // Polygon: the straight top edge ends where the corner arcs start.
        n if n >= 3 && grow == 0.0 => {
            let tol = ey * 0.01;
            let top = pts
                .iter()
                .filter(|p| p.1.abs() >= ey - tol)
                .map(|p| p.0.abs())
                .fold(0.0, f64::max);
            let shoelace: f64 = (0..n)
                .map(|i| {
                    let (p, q) = (pts[i], pts[(i + 1) % n]);
                    p.0 * q.1 - q.0 * p.1
                })
                .sum();
            ((ex - top).clamp(0.0, ex.min(ey)), shoelace.abs() / 2.0)
        }
        _ => return 0.0,
    };
    let ideal = 4.0 * ex * ey - (4.0 - std::f64::consts::PI) * r * r;
    if (area - ideal).abs() <= 0.02 * ideal {
        r
    } else {
        0.0
    }
}

fn bbox(pts: &[Point]) -> Rect {
    let mut r = Rect::new(pts[0], pts[0]);
    for p in pts {
        r.min.x = r.min.x.min(p.x);
        r.min.y = r.min.y.min(p.y);
        r.max.x = r.max.x.max(p.x);
        r.max.y = r.max.y.max(p.y);
    }
    r
}

/// `(wire (path L W x y ...))` or `(via NAME x y)` → tracks / vias on `board`.
fn read_route_item(
    item: &Sexpr,
    net: NetId,
    ctx: &Ctx,
    f: Frame,
    board: &mut Board,
) -> Result<(), IoError> {
    match item.head() {
        Some("wire") => {
            for path in item.children("path") {
                let Some(layer) = path.atom(0).and_then(|l| ctx.layer(l)) else {
                    continue;
                };
                let v = nums(&path.args()[1..])?;
                let Some((&w, coords)) = v.split_first() else {
                    continue;
                };
                let pts: Vec<Point> = coords.chunks_exact(2).map(|c| f.pt(c[0], c[1])).collect();
                for s in pts.windows(2) {
                    board.tracks.push(Track {
                        start: s[0],
                        end: s[1],
                        width: f.len(w),
                        layer,
                        net,
                    });
                }
            }
        }
        Some("via") => {
            let (x, y) = (num(item.atom(1))?, num(item.atom(2))?);
            let (diameter, drill) = match item.atom(0).and_then(|name| ctx.vias.get(name)) {
                Some(&(d, drill)) if d == board.rules.via_diameter => {
                    (d, drill.unwrap_or(board.rules.via_drill))
                }
                Some(&(d, drill)) => (d, drill.unwrap_or(d / 2)),
                None => (board.rules.via_diameter, board.rules.via_drill),
            };
            board.vias.push(Via {
                at: f.pt(x, y),
                diameter,
                drill,
                from: LayerId(0),
                to: LayerId(ctx.n_layers - 1),
                net,
            });
        }
        _ => {}
    }
    Ok(())
}

/// Load the routes of a session file (e.g. Freerouting's result) onto `board`.
/// Nets are matched by name. A session holds the complete routing, so it replaces the
/// tracks and vias already on `board` (as KiCad's import does). Returns the number of nets
/// found.
pub fn apply_ses(board: &mut Board, src: &str) -> Result<usize, IoError> {
    let root = sexpr::parse(src)?;
    if root.head() != Some("session") {
        return Err(bad(
            "not a Specctra session file (expected `(session ...)`)",
        ));
    }
    let routes = root
        .child("routes")
        .ok_or_else(|| bad("missing (routes)"))?;
    let res = routes
        .child("resolution")
        .ok_or_else(|| bad("missing (resolution)"))?;
    let per_unit = num(res.atom(1))?;
    let unit = res.atom(0).unwrap_or("um");
    let mut nm = unit_nm(unit).ok_or_else(|| bad("unknown unit"))?;
    if board.easyeda.is_some() && unit.eq_ignore_ascii_case("mil") {
        nm *= EASYEDA_UNITS_PER_MIL;
    }
    let frame = Frame { nm: nm / per_unit };
    let ctx = Ctx {
        frame,
        layers: board
            .layers
            .iter()
            .map(|l| (l.name.clone(), l.id.0))
            .collect(),
        n_layers: board.layers.len() as u8,
        vias: via_sizes(routes.child("library_out"), frame),
    };
    let names: HashMap<String, NetId> = board.nets.iter().map(|n| (n.name.clone(), n.id)).collect();
    board.tracks.clear();
    board.vias.clear();
    let mut found = 0;
    if let Some(network) = routes.child("network_out") {
        for n in network.children("net") {
            let Some(&id) = n.atom(0).and_then(|name| names.get(name)) else {
                continue;
            };
            found += 1;
            for item in n.args() {
                read_route_item(item, id, &ctx, frame, board)?;
            }
        }
    }
    Ok(found)
}

/// Write the board's tracks and vias as a Specctra session KiCad can import
/// (Pcbnew: File → Import → Specctra Session). For a board from EasyEDA: in the unit and with
/// the names of vias of its DSN, as Freerouting does.
pub fn to_ses(board: &Board) -> String {
    use std::fmt::Write;
    let (resolution, nm_per_unit) = match board.easyeda {
        Some(_) => ("mil 1000", 25_400.0 * EASYEDA_UNITS_PER_MIL / 1000.0),
        None => ("um 10", 100.0),
    };
    let c = |v: Nm| (v as f64 / nm_per_unit).round() as i64;
    let q = |s: &str| format!("\"{}\"", s.replace('"', ""));
    let layer_name = |l: LayerId| {
        board
            .layers
            .get(l.0 as usize)
            .map(|l| l.name.clone())
            .unwrap_or_else(|| format!("L{}", l.0))
    };
    let r = &board.rules;
    let via_name = |(diameter, drill): (Nm, Nm)| {
        let known = board.easyeda.iter().flat_map(|e| &e.vias);
        let size = ViaSize { diameter, drill };
        if let Some((name, _)) = known.into_iter().find(|&(_, &v)| v == size) {
            return name.clone();
        }
        format!(
            "Via[0-{}]_{}:{}_um",
            board.layers.len().saturating_sub(1),
            diameter as f64 / 1000.0,
            drill as f64 / 1000.0
        )
    };
    // The router's via, then the other sizes of vias that were there before routing.
    let mut via_sizes = vec![(r.via_diameter, r.via_drill)];
    for v in &board.vias {
        if !via_sizes.contains(&(v.diameter, v.drill)) {
            via_sizes.push((v.diameter, v.drill));
        }
    }
    let name = board.name.trim_end_matches(".dsn");

    let mut s = String::new();
    let _ = writeln!(
        s,
        "(session {}\n  (base_design {})\n  (routes\n    (resolution {resolution})",
        q(name),
        q(name)
    );
    let _ = writeln!(
        s,
        "    (parser\n      (host_cad \"Sigil\")\n      (host_version \"{}\")\n    )",
        env!("CARGO_PKG_VERSION")
    );
    let _ = writeln!(s, "    (library_out");
    for size in via_sizes {
        let _ = writeln!(s, "      (padstack {}", q(&via_name(size)));
        for l in &board.layers {
            let _ = writeln!(s, "        (shape (circle {} {} 0 0))", l.name, c(size.0));
        }
        let _ = writeln!(s, "        (attach off)\n      )");
    }
    let _ = writeln!(s, "    )\n    (network_out");
    for net in &board.nets {
        let tracks: Vec<&Track> = board.tracks.iter().filter(|t| t.net == net.id).collect();
        let vias: Vec<&Via> = board.vias.iter().filter(|v| v.net == net.id).collect();
        if tracks.is_empty() && vias.is_empty() {
            continue;
        }
        let _ = writeln!(s, "      (net {}", q(&net.name));
        for t in tracks {
            let _ = writeln!(
                s,
                "        (wire (path {} {} {} {} {} {}))",
                layer_name(t.layer),
                c(t.width),
                c(t.start.x),
                -c(t.start.y),
                c(t.end.x),
                -c(t.end.y)
            );
        }
        for v in vias {
            let _ = writeln!(
                s,
                "        (via {} {} {})",
                q(&via_name((v.diameter, v.drill))),
                c(v.at.x),
                -c(v.at.y)
            );
        }
        let _ = writeln!(s, "      )");
    }
    let _ = writeln!(s, "    )\n  )\n)");
    s
}
