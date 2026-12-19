use sigil_core::{LayerId, Point, mm, plane::Fill};
use sigil_io::kicad;

/// Real KiCad 10 (version 20260206, no top-level `(net ...)` table) output from
/// `scripts/gen_back_side_test.py`: 12 footprints on F.Cu and B.Cu at six angles,
/// checked against KiCad's own pad positions and bounding boxes (`data/back-side.pads.txt`).
#[test]
fn kicad_10_pads_on_the_back_are_where_kicad_has_them() {
    let b = kicad::from_str(include_str!("data/back-side.kicad_pcb")).unwrap();
    assert_eq!(b.layers.len(), 4);
    assert_eq!(b.nets.len(), 4);
    for expected in ["N1", "N2", "N3", "N4"] {
        let net = b
            .nets
            .iter()
            .find(|n| n.name == expected)
            .unwrap_or_else(|| panic!("missing net {expected}"));
        assert_eq!(b.pads_of(net.id).count(), 12);
    }

    let mut seen = 0;
    for line in include_str!("data/back-side.pads.txt").lines().skip(1) {
        let f: Vec<&str> = line.split(' ').collect();
        let pad = b
            .pads
            .iter()
            .find(|p| p.name.as_deref() == Some(f[0]))
            .unwrap_or_else(|| panic!("no pad {}", f[0]));
        assert!(pad.net.is_some(), "pad {} lost its net", f[0]);
        let bb = pad.shape.bbox(pad.at);
        let ours = [pad.at.x, pad.at.y, bb.width(), bb.height()];
        for (i, v) in ours.into_iter().enumerate() {
            let kicad_nm: i64 = f[i + 1].parse().unwrap();
            assert!((v - kicad_nm).abs() <= 1_000, "{line}: {ours:?}");
        }
        let layers: Vec<&str> = pad
            .layers
            .iter()
            .map(|l| b.layers[l.0 as usize].name.as_str())
            .collect();
        match f[5] {
            "all" => {
                assert_eq!(layers.len(), 4, "{line}");
                assert_eq!(pad.drill, Some(mm(1.0)), "{line}");
            }
            one => {
                assert_eq!(layers, [one], "{line}");
                assert_eq!(pad.drill, None, "{line}");
            }
        }
        seen += 1;
    }
    assert_eq!(seen, b.pads.len());

    let drc = sigil_core::drc::check(&b);
    assert_eq!(drc.unconnected, 4 * 11);
    assert!(drc.violations.is_empty(), "{:?}", drc.violations);
}

#[test]
fn kicad_10_inline_nets_arcs_netless_copper_and_no_pour_windows() {
    let src = r#"
(kicad_pcb
  (version 20260206)
  (generator "pcbnew")
  (generator_version "10.0")
  (layers
    (0 "F.Cu" signal)
    (4 "In1.Cu" signal)
    (6 "In2.Cu" signal)
    (2 "B.Cu" signal)
    (25 "Edge.Cuts" user)
  )
  (footprint "BoardOutline" (layer "F.Cu") (at 0 0)
    (property "Reference" "BRD")
    (fp_line (start 0 0) (end 40 0) (layer "Edge.Cuts"))
    (fp_line (start 40 0) (end 40 30) (layer "Edge.Cuts"))
    (fp_line (start 40 30) (end 0 30) (layer "Edge.Cuts"))
    (fp_line (start 0 30) (end 0 0) (layer "Edge.Cuts"))
  )
  (footprint "Conn" (layer "F.Cu") (at 5 15)
    (property "Reference" "J1")
    (pad "1" thru_hole circle (at 0 0) (size 1.6 1.6) (drill 0.9) (layers "*.Cu") (net "GND"))
    (pad "2" smd rect (at 0 -5) (size 1.0 1.0) (layers "F.Cu") (net "1"))
  )
  (footprint "Conn" (layer "F.Cu") (at 35 15)
    (property "Reference" "J2")
    (pad "1" thru_hole circle (at 0 0) (size 1.6 1.6) (drill 0.9) (layers "*.Cu") (net "GND"))
    (pad "2" smd rect (at 0 -5) (size 1.0 1.0) (layers "F.Cu") (net "1"))
  )
  (arc (start 5 10) (mid 20 6) (end 35 10) (width 0.25) (layer "F.Cu") (net "1"))
  (segment (start 10 25) (end 20 25) (width 0.4) (layer "F.Cu") (net ""))
  (via (at 25 25) (size 0.8) (drill 0.4) (layers "F.Cu" "B.Cu") (net ""))
  (zone
    (net "GND")
    (layer "In1.Cu")
    (connect_pads (clearance 0.3))
    (fill (thermal_gap 0.4))
    (polygon (pts (xy 2 2) (xy 38 2) (xy 38 28) (xy 2 28)))
  )
  (zone
    (layers "In*.Cu")
    (keepout
      (tracks allowed)
      (vias allowed)
      (copperpour not_allowed)
    )
    (polygon (pts (xy 15 -2) (xy 25 -2) (xy 25 20) (xy 15 20)))
  )
)
"#;

    let b = kicad::from_str(src).unwrap();
    assert_eq!(b.outline.width(), mm(40.0));
    assert_eq!(b.outline.height(), mm(30.0));
    assert_eq!(b.nets.len(), 2);
    assert!(b.nets.iter().any(|n| n.name == "GND"));
    // Even a numeric-looking net name in KiCad 10 is interned by name without a net table.
    assert!(b.nets.iter().any(|n| n.name == "1"));

    // Curved arc connects J1-2 and J2-2; GND pads are connected on In1.Cu around the window.
    assert!(!b.tracks.is_empty());
    // Net-less segment and via become keep-out obstacles (not dropped), while the no-pour
    // rule area punches a hole in the plane instead of blocking tracks/vias.
    assert_eq!(b.keepouts.len(), 2);
    assert_eq!(b.planes.len(), 1);
    assert_eq!(b.planes[0].layer, LayerId(1));
    assert_eq!(b.planes[0].holes.len(), 1);

    let fill = Fill::new(&b, 0);
    // Inside the pour window: no copper.
    assert!(!fill.covers(Point::new(mm(20.0), mm(10.0))));
    // Outside the plane outline where the rule area overhangs (y = 0.5 mm < 2 mm): STILL no copper.
    assert!(!fill.covers(Point::new(mm(20.0), mm(0.5))));
    // Below the window (y = 24 mm): plane copper bridges left and right sides, so J1-1 and J2-1 join.
    assert!(fill.covers(Point::new(mm(20.0), mm(24.0))));

    let drc = sigil_core::drc::check(&b);
    assert_eq!(drc.unconnected, 0, "{drc:#?}");
    assert!(drc.violations.is_empty(), "{:?}", drc.violations);
}
