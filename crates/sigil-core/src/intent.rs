//! What a net is for ([`NetRole`]), guessed from its name, and how well each kind is routed.
//!
//! A netlist says what is connected, not why. A designer sees `USB_D+` or `+3V3` and knows how to
//! lay it. [`guess`] knows the common names; whoever knows more (a person, a language model) may
//! set [`Net::role`](crate::Net) instead. A role never changes a rule: widths and clearances are
//! those of the board, so a wrong one costs quality but cannot make a fault.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::{
    board::{Board, NetId, tracks_length},
    geom::Point,
    units::Nm,
};

/// What a net is for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum NetRole {
    Ground,
    Power,
    Clock,
    /// One half of a differential pair.
    Differential,
    /// Fast data or RF.
    Fast,
    Analog,
    /// Anything else, and names that say nothing.
    #[default]
    Signal,
    /// LEDs, buttons, key matrices, relays.
    Slow,
}

impl NetRole {
    pub const ALL: [NetRole; 8] = [
        Self::Ground,
        Self::Power,
        Self::Clock,
        Self::Differential,
        Self::Fast,
        Self::Analog,
        Self::Signal,
        Self::Slow,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Ground => "ground",
            Self::Power => "power",
            Self::Clock => "clock",
            Self::Differential => "differential",
            Self::Fast => "fast",
            Self::Analog => "analog",
            Self::Signal => "signal",
            Self::Slow => "slow",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.name() == name)
    }

    pub fn is_signal(&self) -> bool {
        *self == Self::Signal
    }
}

/// Roles of all nets of `board`, guessed from their names.
pub fn guess(board: &Board) -> HashMap<NetId, NetRole> {
    let names: HashSet<String> = board.nets.iter().map(|n| plain(&n.name)).collect();
    let nets = board.nets.iter();
    nets.map(|n| (n.id, role_of(&plain(&n.name), &names)))
        .collect()
}

/// The name without its sheet, KiCad's marks for a bar, and case.
fn plain(name: &str) -> String {
    let name = name.replace("{slash}", "|");
    let last = match name.find("Net-(") {
        Some(i) => &name[i..],
        None => name.rsplit('/').next().unwrap_or(&name),
    };
    last.replace(['~', '{', '}', '"'], "").to_uppercase()
}

fn role_of(name: &str, names: &HashSet<String>) -> NetRole {
    // Named by the tool after a pin: says nothing, whatever the part is called. Except two
    // pins of a part that make a pair: `Net-(U1-UD+)`.
    if name.starts_with("NET-(") && is_pair(name, names) {
        return NetRole::Differential;
    }
    if name.starts_with("NET-(") || name.starts_with("UNCONNECTED") {
        return NetRole::Signal;
    }
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    // Words without the number at their end: `ADC12`, `LED1`.
    let stems: Vec<&str> = words
        .iter()
        .map(|w| w.trim_end_matches(|c: char| c.is_ascii_digit()))
        .collect();
    let any = |list: &[&str]| stems.iter().any(|w| list.contains(w));
    if words.iter().any(|w| w.contains("GND")) || any(&["VSS", "VSSA", "EARTH"]) {
        NetRole::Ground
    } else if is_pair(name, names) {
        NetRole::Differential
    } else if any(&["VREF", "AREF", "SENSE", "ISENSE", "VSENSE"]) {
        NetRole::Analog
    } else if is_supply(name, &words, &stems) {
        NetRole::Power
    } else if stems.iter().any(|w| is_clock(w)) {
        NetRole::Clock
    } else if any(&["LED", "BTN", "BUTTON", "ROW", "COL", "KEY", "RELAY", "SW"]) {
        NetRole::Slow
    } else if any(&[
        "MOSI", "MISO", "SDI", "SDO", "DAT", "CMD", "QSPI", "SDIO", "RF", "ANT", "SWDIO",
    ]) {
        NetRole::Fast
    } else if any(&["ADC", "AIN", "ANALOG", "MIC", "AUDIO"]) {
        NetRole::Analog
    } else {
        NetRole::Signal
    }
}

fn is_clock(stem: &str) -> bool {
    ["CLK", "SCK", "BCK", "LRCK", "XTAL", "CLOCK"]
        .iter()
        .any(|c| stem.ends_with(c) || stem.starts_with(c))
        || ["OSC", "XIN", "XOUT", "XI", "XO", "BCLK", "MCLK"].contains(&stem)
}

/// `+5V`, `3V3`, `3.3V`, `-12V`, `VCC`, `VDD_1V8`, `VBUS`, `BAT+`.
fn is_supply(name: &str, words: &[&str], stems: &[&str]) -> bool {
    let voltage = |w: &str| {
        let digits = w.trim_start_matches(|c: char| c.is_ascii_digit());
        let after = digits.strip_prefix('V');
        digits.len() < w.len()
            && after.is_some_and(|a| a.chars().all(|c| c.is_ascii_digit() || c == 'A'))
    };
    let known = [
        "VCC", "VDD", "VDDA", "VCCA", "VCCIO", "VDDIO", "VEE", "VAA", "VPP", "VBUS", "VBAT", "VIN",
        "VSYS", "BATT", "AVCC", "AVDD", "DVDD", "PVDD",
    ];
    // A voltage in the middle of a name may be anything (`LEVEL_5V_OK`).
    let edge =
        words.first().is_some_and(|w| voltage(w)) || words.last().is_some_and(|w| voltage(w));
    let signed = name.starts_with(['+', '-'])
        && name[1..].starts_with(|c: char| c.is_ascii_digit() || c == 'V');
    let battery = matches!(name, "BAT+" | "BAT-" | "BAT");
    // `VCC_EN` and the like switch a supply; they are not one.
    let control = ["EN", "ENABLE", "OK", "PG", "PGOOD", "ON", "FAULT", "CTRL"];
    let steers = stems.iter().any(|w| control.contains(w));
    !steers && (edge || signed || battery || stems.first().is_some_and(|w| known.contains(w)))
}

/// Is there another net that differs only in the sign at the end?
fn is_pair(name: &str, names: &HashSet<String>) -> bool {
    mates(name).iter().any(|(mate, _)| names.contains(mate))
}

/// What the other half of a pair with this name could be called, and whether this is the positive one.
fn mates(name: &str) -> Vec<(String, bool)> {
    let marks = [
        ("_P", "_N"),
        ("+", "-"),
        ("DP", "DM"),
        ("DP", "DN"),
        ("USBP", "USBN"),
        ("CANH", "CANL"),
        ("CAN_H", "CAN_L"),
    ];
    let (name, close) = match name.strip_suffix(')') {
        Some(pin) => (pin, ")"),
        None => (name, ""),
    };
    let both = marks
        .iter()
        .flat_map(|&(p, n)| [(p, n, true), (n, p, false)]);
    both.filter_map(|(own, other, positive)| {
        let stem = name.strip_suffix(own)?;
        // A bare sign also marks the poles of a battery or a load.
        let word = stem.rsplit(|c: char| !c.is_alphanumeric()).next();
        let word = word
            .unwrap_or("")
            .trim_end_matches(|c: char| c.is_ascii_digit());
        let fast = [
            "D", "UD", "DP", "USB", "TX", "RX", "CLK", "TD", "RD", "CK", "TRD",
        ];
        (own.len() > 1 || fast.contains(&word)).then(|| (format!("{stem}{other}{close}"), positive))
    })
    .collect()
}

/// The differential pairs of `board` by name, the positive net first.
pub fn pairs(board: &Board) -> Vec<(NetId, NetId)> {
    // Both halves are on the same sheet.
    let sheet = |name: &str| {
        name.rfind('/')
            .map_or(String::new(), |i| name[..i].to_string())
    };
    let by_name: HashMap<(String, String), NetId> = board
        .nets
        .iter()
        .map(|n| ((sheet(&n.name), plain(&n.name)), n.id))
        .collect();
    let mut taken: HashSet<NetId> = HashSet::new();
    let mut out = Vec::new();
    for net in &board.nets {
        for (mate, positive) in mates(&plain(&net.name)) {
            let Some(&other) = by_name.get(&(sheet(&net.name), mate)) else {
                continue;
            };
            if positive && other != net.id && !taken.contains(&net.id) && !taken.contains(&other) {
                taken.extend([net.id, other]);
                out.push((net.id, other));
            }
        }
    }
    out
}

/// How the differential pairs came out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PairStats {
    /// Pairs with two pads or more on both nets.
    pub pairs: usize,
    pub vias: usize,
    /// Length of all their tracks, and of the part with the other net next to it.
    pub length: Nm,
    pub coupled: Nm,
    /// Sum of the differences in length between the two nets of a pair.
    pub skew: Nm,
}

/// The copper of the pairs on `board`. A track is coupled where the other net is on the same layer
/// no further away than one and a half times width and clearance.
pub fn pair_stats(board: &Board) -> PairStats {
    const SAMPLE: f64 = 100_000.0;
    let mut out = PairStats::default();
    for (p, n) in pairs(board) {
        if board.pads_of(p).count() < 2 || board.pads_of(n).count() < 2 {
            continue;
        }
        out.pairs += 1;
        out.vias += (board.vias.iter())
            .filter(|v| v.net == p || v.net == n)
            .count();
        let pitch = board.track_width_of(p).max(board.track_width_of(n))
            + board.clearance_of(p).max(board.clearance_of(n));
        let of = |net| -> Vec<_> { board.tracks.iter().filter(|t| t.net == net).collect() };
        let nets = [of(p), of(n)];
        let mut lengths = [0; 2];
        for (i, tracks) in nets.iter().enumerate() {
            for t in tracks {
                let length = tracks_length(std::slice::from_ref(*t));
                lengths[i] += length;
                let samples = (length as f64 / SAMPLE).ceil().max(1.0) as i64;
                let near = |k: &i64| {
                    let f = (*k as f64 + 0.5) / samples as f64;
                    let at = |a: Nm, b: Nm| a + ((b - a) as f64 * f) as Nm;
                    let at = Point::new(at(t.start.x, t.end.x), at(t.start.y, t.end.y));
                    nets[1 - i].iter().any(|o| {
                        let d = crate::point_segment_distance(at, o.start, o.end);
                        o.layer == t.layer && d <= 1.5 * pitch as f64
                    })
                };
                let near = (0..samples).filter(near).count() as i64;
                out.coupled += length * near / samples;
            }
        }
        out.length += lengths[0] + lengths[1];
        out.skew += (lengths[0] - lengths[1]).abs();
    }
    out
}

/// How the nets of one role came out.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RoleStats {
    /// Nets with two pads or more.
    pub nets: usize,
    pub vias: usize,
    pub length: Nm,
    /// Length of 45° spanning trees over the pads: about the least there can be.
    pub ideal: Nm,
    /// Length over width, summed over the tracks: the resistance in squares of copper.
    pub squares: f64,
}

/// The copper on `board` per role.
pub fn stats(board: &Board, roles: &HashMap<NetId, NetRole>) -> BTreeMap<NetRole, RoleStats> {
    let mut out: BTreeMap<NetRole, RoleStats> = BTreeMap::new();
    for net in &board.nets {
        let pads: Vec<Point> = board.pads_of(net.id).map(|p| p.at).collect();
        if pads.len() < 2 {
            continue;
        }
        let s = out
            .entry(roles.get(&net.id).copied().unwrap_or_default())
            .or_default();
        s.nets += 1;
        s.vias += board.vias.iter().filter(|v| v.net == net.id).count();
        for t in board.tracks.iter().filter(|t| t.net == net.id) {
            let length = tracks_length(std::slice::from_ref(t));
            s.length += length;
            s.squares += length as f64 / t.width.max(1) as f64;
        }
        s.ideal += spanning(&pads);
    }
    out
}

/// Length of the shortest spanning tree with 45° edges (Prim).
fn spanning(pads: &[Point]) -> Nm {
    let dist = |a: Point, b: Point| {
        let (dx, dy) = ((a.x - b.x).abs() as f64, (a.y - b.y).abs() as f64);
        dx.max(dy) + (std::f64::consts::SQRT_2 - 1.0) * dx.min(dy)
    };
    let mut left: Vec<(f64, Point)> = pads[1..].iter().map(|&p| (dist(pads[0], p), p)).collect();
    let mut sum = 0.0;
    while let Some(k) = (0..left.len()).min_by(|&a, &b| left[a].0.total_cmp(&left[b].0)) {
        let (d, p) = left.swap_remove(k);
        sum += d;
        left.iter_mut().for_each(|q| q.0 = q.0.min(dist(p, q.1)));
    }
    sum.round() as Nm
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Net, Rect, mm};

    fn roles(names: &[&str]) -> Vec<NetRole> {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(10.0), mm(10.0)));
        let mut b = Board::with_signal_layers(area, 2);
        let ids = 0..names.len() as u32;
        b.nets = ids.map(|i| Net::new(NetId(i), names[i as usize])).collect();
        let found = guess(&b);
        b.nets.iter().map(|n| found[&n.id]).collect()
    }

    #[test]
    fn names_that_say_what_they_are() {
        use NetRole::*;
        for (name, role) in [
            ("GND", Ground),
            ("/Power/AGND", Ground),
            ("+3V3", Power),
            ("3.3V", Power),
            ("-12V", Power),
            ("/VDD_1V8", Power),
            ("VBUS", Power),
            ("/Connectors/SPI.SCK", Clock),
            ("OSC_IN", Clock),
            ("/SPI_MOSI", Fast),
            ("ADC12", Analog),
            ("VREF_EXT", Analog),
            ("LED3", Slow),
            ("row4", Slow),
            ("/A14", Signal),
            ("~{RESET}", Signal),
        ] {
            assert_eq!(roles(&[name]), [role], "{name}");
        }
    }

    #[test]
    fn names_that_only_look_like_it() {
        for name in [
            "VCC_EN",
            "/Clock generator/Co",
            "Net-(LED1-Pad2)",
            "PGOOD",
            "N$17",
        ] {
            assert_eq!(roles(&[name]), [NetRole::Signal], "{name}");
        }
    }

    #[test]
    fn a_pair_needs_both_halves() {
        use NetRole::*;
        assert_eq!(roles(&["USB_D+", "USB_D-"]), [Differential; 2]);
        assert_eq!(roles(&["/CSI_CLK_P", "/CSI_CLK_N"]), [Differential; 2]);
        assert_eq!(roles(&["D+", "D7"]), [Signal; 2]);
        // The poles of something are not a pair.
        assert_eq!(roles(&["LOAD+", "LOAD-"]), [Signal; 2]);
        assert_eq!(roles(&["BAT+", "BAT-"]), [Power; 2]);
    }

    #[test]
    fn pairs_are_on_one_sheet() {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(10.0), mm(10.0)));
        let mut b = Board::with_signal_layers(area, 2);
        let names = [
            "/A/D-",
            "/B/D+",
            "/A/D+",
            "/B/D-",
            "/C/D+",
            "Net-(U1-UD-)",
            "Net-(U1-UD+)",
            "Net-(U2-IN+)",
            "Net-(U2-IN-)",
            "Net-(U3-UD+)",
        ];
        let ids = 0..names.len() as u32;
        b.nets = ids.map(|i| Net::new(NetId(i), names[i as usize])).collect();
        let id = NetId;
        assert_eq!(pairs(&b), [(id(1), id(3)), (id(2), id(0)), (id(6), id(5))]);
        assert_eq!(guess(&b)[&id(6)], NetRole::Differential);
    }

    #[test]
    fn a_spanning_tree_uses_near_pads() {
        let p = |x: f64, y: f64| Point::new(mm(x), mm(y));
        assert_eq!(spanning(&[p(0.0, 0.0), p(4.0, 0.0), p(2.0, 0.0)]), mm(4.0));
    }
}
