//! Keep-outs and pre-routed copper in a small hand-written DSN.

use sigil_core::{LayerId, PadShape, Point, ViaSize, mm};
use sigil_io::specctra;

fn dsn(structure: &str, wiring: &str) -> String {
    format!(
        r#"(pcb test.dsn
  (parser (string_quote ") (space_in_quoted_tokens on))
  (resolution um 10) (unit um)
  (structure
    (layer F.Cu (type signal)) (layer B.Cu (type signal))
    (boundary (path pcb 0 0 0 20000 0 20000 -20000 0 -20000 0 0))
    {structure}
    (via "Via[0-1]_600:300_um")
    (rule (width 200) (clearance 200)))
  (placement (component IMG (place U1 5000 -5000 back 90 (PN x))))
  (library
    (image IMG
      (pin P 1 0 0)
      (keepout "" (circle F.Cu 1000 2000 500)))
    (padstack P (shape (circle F.Cu 800)) (attach off))
    (padstack "Via[0-1]_600:300_um" (shape (circle F.Cu 600)) (shape (circle B.Cu 600)))
    (padstack "Via[0-1]_900:400_um" (shape (circle F.Cu 900)) (shape (circle B.Cu 900))))
  (network (net A (pins U1-1)))
  (wiring {wiring}))"#
    )
}

#[test]
fn keepouts_load() {
    let b = specctra::dsn_from_str(&dsn(
        r#"(keepout "a" (polygon F.Cu 0 1000 -1000 3000 -1000 3000 -3000 1000 -3000)
             (window (polygon F.Cu 0 1500 -1500 2500 -1500 2500 -2500 1500 -2500)))
           (via_keepout "" (rect signal 10000 -10000 12000 -12000))
           (wire_keepout "" (path B.Cu 400 0 -15000 5000 -15000 5000 -18000))
           (place_keepout "" (rect signal 0 0 1 -1))"#,
        "",
    ))
    .unwrap();
    // Four shapes in the structure (a path is one per segment) and one in the footprint.
    assert_eq!(b.keepouts.len(), 5);
    let [area, via, wire, _, hole] = &b.keepouts[..] else {
        unreachable!()
    };
    let at = |k: &sigil_core::Keepout, x: f64, y: f64| {
        let p = Point::new(mm(x), mm(y));
        k.distance(p, p)
    };
    assert!((area.tracks, area.vias) == (true, true) && area.layers == [LayerId(0)]);
    assert!(at(area, 1.2, 1.2) <= 0.0);
    assert_eq!(at(area, 2.0, 2.0), mm(0.5) as f64, "inside the window");
    assert!((via.tracks, via.vias) == (false, true) && via.on_layer(LayerId(1)));
    assert!((wire.tracks, wire.vias) == (true, false) && wire.layers == [LayerId(1)]);
    assert_eq!(at(wire, 2.0, 15.7), mm(0.5) as f64);
    // Footprint on the back, turned by 90°: (2, 0.5) → mirrored (-2, 0.5) → (-0.5, -2)
    // in DSN axes (y up), on the other layer.
    assert_eq!(hole.layers, [LayerId(1)]);
    assert_eq!(hole.outline, [Point::new(mm(4.5), mm(7.0))]);
    assert_eq!(hole.grow, mm(0.5));
}

/// KiCad writes a hole in the board's outline as a polygon on `signal`; its keep-out areas
/// name a copper layer. Other programs may mean a plain keep-out by the former.
#[test]
fn holes_in_the_board_are_cutouts() {
    let areas = r#"(keepout "" (polygon signal 0 1000 -1000 3000 -1000 3000 -3000))
        (keepout "" (polygon F.Cu 0 6000 -1000 9000 -1000 9000 -3000))"#;
    let cutouts = |src: &str| -> Vec<bool> {
        let b = specctra::dsn_from_str(src).unwrap();
        b.keepouts.iter().map(|k| k.cutout).collect()
    };
    let src = dsn(areas, "");
    // The last one is the hole of the footprint.
    assert_eq!(cutouts(&src), [false, false, false]);
    let kicad = src.replace("(parser ", r#"(parser (host_cad "KiCad's Pcbnew") "#);
    assert_eq!(cutouts(&kicad), [true, false, false]);
}

#[test]
fn unknown_keepout_shape_is_an_error() {
    let r = specctra::dsn_from_str(&dsn(r#"(keepout "" (qarc F.Cu 0 0 0 1 1 1 0))"#, ""));
    assert!(r.is_err());
}

/// Via sizes come from the padstack and survive the session; copper without a net is an
/// obstacle.
#[test]
fn prerouted_copper_loads() {
    let b = specctra::dsn_from_str(&dsn(
        "",
        r#"(wire (path F.Cu 250 5000 -5000 9000 -5000) (net A) (type protect))
           (via "Via[0-1]_900:400_um" 9000 -5000 (net A) (type protect))
           (wire (path F.Cu 300 1000 -18000 9000 -18000) (type protect))"#,
    ))
    .unwrap();
    assert_eq!((b.tracks.len(), b.vias.len()), (1, 1));
    assert_eq!((b.vias[0].diameter, b.vias[0].drill), (mm(0.9), mm(0.4)));
    let bare = b.keepouts.last().unwrap();
    assert_eq!((bare.outline.len(), bare.grow), (2, mm(0.15)));

    let mut again = b.clone();
    specctra::apply_ses(&mut again, &specctra::to_ses(&b)).unwrap();
    assert_eq!((&again.tracks, &again.vias), (&b.tracks, &b.vias));
}

/// A class names its via; a class with the board's via, or with one that is not in the
/// library, has no size of its own.
#[test]
fn vias_of_net_classes_load() {
    let src = dsn("", "").replace(
        "(network (net A (pins U1-1)))",
        r#"(network (net A (pins U1-1)) (net B) (net C) (net D)
          (class big A (circuit (use_via "Via[0-1]_900:400_um")) (rule (width 200)))
          (class same B (circuit (use_via "Via[0-1]_600:300_um")))
          (class unknown C (circuit (use_via nothing))))"#,
    );
    let b = specctra::dsn_from_str(&src).unwrap();
    let big = ViaSize {
        diameter: mm(0.9),
        drill: mm(0.4),
    };
    let vias: Vec<_> = b.nets.iter().map(|n| n.via).collect();
    assert_eq!(vias, [Some(big), None, None, None]);
    assert_eq!(b.via_of(b.nets[0].id), big);
    assert_eq!(b.via_of(b.nets[1].id), b.rules.via());
}

/// Zones load as planes: with windows, on a power layer, and also for a net without pins.
#[test]
fn planes_load() {
    let src = dsn(
        r#"(plane A (polygon B.Cu 0 0 0 20000 0 20000 -20000 0 -20000 0 0)
             (window (polygon B.Cu 0 5000 -5000 6000 -5000 6000 -6000)))
           (plane LONELY (polygon F.Cu 0 1000 -1000 3000 -1000 3000 -3000))"#,
        "",
    )
    .replace("(layer B.Cu (type signal))", "(layer B.Cu (type power))");
    let b = specctra::dsn_from_str(&src).unwrap();
    assert!(!b.is_plane_layer(LayerId(0)) && b.is_plane_layer(LayerId(1)));
    let [a, lonely] = &b.planes[..] else {
        panic!("{:?}", b.planes)
    };
    assert_eq!((a.layer, lonely.layer), (LayerId(1), LayerId(0)));
    // The closing point is not repeated.
    assert_eq!(
        (a.outline.len(), a.holes.len(), a.holes[0].len()),
        (4, 1, 3)
    );
    assert_eq!(a.outline[2], Point::new(mm(20.0), mm(20.0)));
    assert_eq!(b.net(a.net).unwrap().name, "A");
    assert_eq!(b.net(lonely.net).unwrap().name, "LONELY");
}

/// KiCad's layer type is a label: an outer `power` layer without a plane carries tracks. An
/// inner one stays closed.
#[test]
fn outer_power_layer_without_a_plane_is_a_signal_layer() {
    let src = dsn("", "").replace(
        "(layer B.Cu (type signal))",
        "(layer In1.Cu (type power)) (layer B.Cu (type power))",
    );
    let b = specctra::dsn_from_str(&src).unwrap();
    let closed: Vec<bool> = (0..3).map(|l| b.is_plane_layer(LayerId(l))).collect();
    assert_eq!(closed, [false, true, false]);
}

/// KiCad draws rounded pads a little too large; the name of the padstack has the real size.
/// Also for a pin turned by 90°, and not when the name does not fit the outline.
#[test]
fn rounded_pads_have_their_real_size() {
    let outline = "-125.238 350  -120.462 374.009  -106.862 394.362  -86.509 407.962
        -62.5 412.738  62.5 412.738  86.509 407.962  106.862 394.362  120.462 374.009
        125.238 350  125.238 -350  120.462 -374.009  106.862 -394.362  86.509 -407.962
        62.5 -412.738  -62.5 -412.738  -86.509 -407.962  -106.862 -394.362
        -120.462 -374.009  -125.238 -350  -125.238 350";
    let load = |name: &str, rotate: &str| {
        let src = format!(
            r#"(pcb t (resolution um 10) (unit um)
              (structure (layer F.Cu (type signal)) (layer B.Cu (type signal))
                (boundary (path pcb 0 0 0 20000 0 20000 -20000 0 -20000 0 0))
                (rule (width 200) (clearance 200)))
              (placement (component X (place U1 5000 -5000 front 0)))
              (library (image X (pin {name} {rotate} 1 0 0))
                (padstack {name} (shape (polygon F.Cu 0 {outline})) (attach off)))
              (network (net A (pins U1-1))))"#
        );
        specctra::dsn_from_str(&src).unwrap().pads[0].shape
    };
    let name = "RoundRect[T]Pad_250.000000x825.000000_62.738000_um_0.000000_0";
    for (rotate, size) in [("", (0.25, 0.825)), ("(rotate 90)", (0.825, 0.25))] {
        let PadShape::RoundRect { w, h, r } = load(name, rotate) else {
            panic!("not a rounded rectangle");
        };
        assert_eq!((w, h), (mm(size.0), mm(size.1)));
        assert!((r - mm(0.0625)).abs() <= 1);
    }
    let other = "RoundRect[T]Pad_300.000000x825.000000_62.738000_um_0.000000_0";
    for name in ["Pad1", other] {
        let PadShape::RoundRect { w, .. } = load(name, "") else {
            panic!("not a rounded rectangle");
        };
        assert_eq!(w, 250_476);
    }
}

/// EasyEDA writes `(PCB` and says `mil` for lengths in units of 10 mil.
#[test]
fn easyeda_files_load_in_their_real_size() {
    let load = |head: &str| {
        let src = format!(
            "({head} '' (resolution mil 1000)
              (structure (boundary (path signal 0 0 0 100 0 100 200 0 200 0 0))
                (rule (clear 0.6)) (rule (width 1))
                (layer 1 (type signal)) (layer 2 (type signal)))
              (placement) (library) (network))"
        );
        specctra::dsn_from_str(&src).unwrap()
    };
    let b = load("PCB");
    assert_eq!(
        (b.outline.width(), b.outline.height()),
        (mm(25.4), mm(50.8))
    );
    assert_eq!(
        (b.rules.track_width, b.rules.clearance),
        (mm(0.254), mm(0.1524))
    );
    assert_eq!(load("pcb").outline.width(), mm(2.54));
}

/// Panels with several `(boundary ...)` polygons load all outlines.
#[test]
fn multiple_boundaries_load_for_panels() {
    let src = "(pcb panel (resolution mm 1000)
      (structure
        (boundary (path signal 0 0 0 10 0 10 10 0 10 0 0))
        (boundary (path signal 0 20 0 30 0 30 10 20 10 20 0))
        (layer F.Cu (type signal)) (layer B.Cu (type signal)))
      (placement) (library) (network))";
    let b = specctra::dsn_from_str(src).unwrap();
    assert_eq!(b.boundary.len(), 4);
    assert_eq!(b.extra_boundaries.len(), 1);
    assert_eq!(b.boundaries().len(), 2);
    assert_eq!(b.outline.width(), mm(30.0));
    assert_eq!(b.outline.height(), mm(10.0));
    assert!(b.contains_point(sigil_core::Point::new(mm(5.0), -mm(5.0))));
    assert!(!b.contains_point(sigil_core::Point::new(mm(15.0), -mm(5.0))));
    assert!(b.contains_point(sigil_core::Point::new(mm(25.0), -mm(5.0))));
}
