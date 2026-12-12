//! Real-board tests on the SolderDemon reference designs.

use sigil_core::{Board, PadShape, Point};
use sigil_io::specctra;

fn example(name: &str) -> String {
    let p = format!(
        "{}/../../examples/boards/solderdemon/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{p}: {e}"))
}

fn z80() -> Board {
    specctra::dsn_from_str(&example("z80.dsn")).unwrap()
}

#[test]
fn z80_loads() {
    let b = z80();
    assert_eq!(b.layers.len(), 2);
    assert_eq!(b.pads.len(), 434);
    assert!(b.nets.len() >= 114, "nets: {}", b.nets.len());
    assert_eq!(b.rules.track_width, 200_000);
    assert_eq!(b.rules.via_diameter, 600_000);
    assert_eq!(b.rules.via_drill, 300_000);
    let gnd = b.nets.iter().find(|n| n.name == "/GND").unwrap();
    assert_eq!(gnd.track_width, Some(400_000), "power class width");
    let unassigned = b.pads.iter().filter(|p| p.net.is_none()).count();
    assert!(unassigned < 20, "{unassigned} pads without a net");
}

#[test]
fn m68k_030_cpu_loads() {
    let b = specctra::dsn_from_str(&example("m68k-030-cpu.dsn")).unwrap();
    assert_eq!(b.layers.len(), 4);
    assert_eq!(b.pads.len(), 858);
}

/// The strongest check of our coordinate transforms (units, y flip, rotations):
/// Freerouting's wires must end on the pads we computed.
#[test]
fn freerouting_wires_land_on_our_pads() {
    let mut b = z80();
    let found = specctra::apply_ses(&mut b, &example("z80.freerouting.ses")).unwrap();
    assert_eq!(found, 95, "nets with routes in the SES");
    assert_eq!(b.vias.len(), 194);

    let ends: Vec<(Point, u32)> = b
        .tracks
        .iter()
        .flat_map(|t| [(t.start, t.net.0), (t.end, t.net.0)])
        .collect();
    let mut connected_pads = 0;
    let mut hit = 0;
    for pad in &b.pads {
        let Some(net) = pad.net else { continue };
        if b.pads_of(net).count() < 2 {
            continue;
        }
        connected_pads += 1;
        let r = pad.shape.bbox(pad.at).inflate(1_000);
        if ends.iter().any(|&(p, n)| n == net.0 && r.contains(p)) {
            hit += 1;
        }
    }
    // A few pads may be reached by a wire passing through rather than ending on them.
    let ratio = hit as f64 / connected_pads as f64;
    assert!(
        ratio > 0.97,
        "only {hit}/{connected_pads} pads touched by a wire end"
    );
}

#[test]
fn ses_roundtrip() {
    let mut b = z80();
    specctra::apply_ses(&mut b, &example("z80.freerouting.ses")).unwrap();
    let out = specctra::to_ses(&b);
    let mut b2 = z80();
    specctra::apply_ses(&mut b2, &out).unwrap();
    assert_eq!(b2.tracks.len(), b.tracks.len());
    assert_eq!(b2.vias.len(), b.vias.len());
    // 100 nm output resolution.
    for (a, c) in b.tracks.iter().zip(&b2.tracks) {
        assert!((a.start.x - c.start.x).abs() <= 100 && (a.end.y - c.end.y).abs() <= 100);
    }
    let _ = PadShape::Circle { d: 0 };
}

/// Freerouting's z80 result is DRC-clean in KiCad; our independent DRC must agree.
/// This pins both the pad model (ovals/round rects) and the DRC itself.
#[test]
fn freerouting_result_is_drc_clean() {
    let mut b = z80();
    specctra::apply_ses(&mut b, &example("z80.freerouting.ses")).unwrap();
    let r = sigil_core::drc::check(&b);
    assert!(
        r.violations.is_empty(),
        "{:#?}",
        &r.violations[..r.violations.len().min(5)]
    );
    assert_eq!(r.unconnected, 0);
    // Without the routes every multi-pad net is open.
    let open = sigil_core::drc::check(&z80());
    assert!(open.unconnected > 95, "{}", open.unconnected);
}
