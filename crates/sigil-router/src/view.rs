//! The board as the router sees it: rules that the search has no notion of, written as rules that
//! it has (ADR-0024).

use std::borrow::Cow;

use sigil_core::{Board, NetId, Nm, Pad, Point, Via, ViaSize, drc::pad_gap};

pub(crate) struct RouterView<'a> {
    pub(crate) board: Cow<'a, Board>,
}

impl<'a> RouterView<'a> {
    /// - A hole asks for `hole_clearance` around it. Where the ring of a via and its net's
    ///   clearance are less than that, the via is wider here by what is missing.
    /// - A pad may ask for more room than the placement leaves it, as a relay contact does next to
    ///   another one: no track could reach the neighbour. It keeps what there is up to there.
    /// - Drawn copper has no net. If it covers a pad so that no track could get there without
    ///   touching it, as an antenna does with its feed, it is of the pad's net.
    pub(crate) fn new(board: &'a Board) -> Self {
        let mut view = Cow::Borrowed(board);
        if board.rules.hole_clearance > 0 {
            let hole = board.rules.hole_clearance;
            let wide = |v: ViaSize, clearance: Nm| ViaSize {
                diameter: v.diameter.max(v.drill + 2 * (hole - clearance)),
                ..v
            };
            let sizes: Vec<_> = (board.nets.iter())
                .map(|n| wide(board.via_of(n.id), board.clearance_of(n.id)))
                .collect();
            let changed = |(n, &v): (&sigil_core::Net, &ViaSize)| board.via_of(n.id) != v;
            if board.nets.iter().zip(&sizes).any(changed) {
                let ours = view.to_mut();
                ours.rules.via_diameter = wide(board.rules.via(), board.rules.clearance).diameter;
                for v in &mut ours.vias {
                    let size = ViaSize {
                        diameter: v.diameter,
                        drill: v.drill,
                    };
                    v.diameter = wide(size, board.clearance_of(v.net)).diameter;
                }
                for (net, v) in ours.nets.iter_mut().zip(sizes) {
                    net.via = (v != ours.rules.via()).then_some(v);
                }
            }
        }
        for (i, pad) in board.pads.iter().enumerate() {
            let Some(asked) = pad.clearance else { continue };
            let room = room_around(board, pad, asked);
            if room < asked {
                view.to_mut().pads[i].clearance = Some(room);
            }
        }
        for (i, pad) in board.pads.iter().enumerate() {
            let drawn = pad.net.is_none() && pad.name.is_none() && pad.drill.is_none();
            if let Some(net) = drawn.then(|| net_below(board, pad)).flatten() {
                view.to_mut().pads[i].net = Some(net);
            }
        }
        Self { board: view }
    }

    /// Give the vias that were routed on this view the size that they have on `board`.
    pub(crate) fn restore(&self, board: &Board, vias: &mut [Via]) {
        if matches!(self.board, Cow::Borrowed(_)) {
            return;
        }
        let size = |b: &Board, n: NetId| b.via_of(n);
        for v in vias {
            if v.diameter == size(&self.board, v.net).diameter {
                v.diameter = size(board, v.net).diameter;
            }
        }
    }
}

/// The net of the pads that touch `drawn` and that it leaves no free side, if it is one.
fn net_below(board: &Board, drawn: &Pad) -> Option<NetId> {
    let asked = board.pad_clearance(drawn);
    let near = drawn.shape.bbox(drawn.at);
    let mut touching = (board.pads.iter())
        .filter(|o| o.net.is_some() && o.layers.iter().any(|l| drawn.layers.contains(l)))
        .filter(|o| {
            let b = o.shape.bbox(o.at);
            b.min.x <= near.max.x
                && near.min.x <= b.max.x
                && b.min.y <= near.max.y
                && near.min.y <= b.max.y
        })
        .filter(|o| pad_gap(drawn, o) <= 0.0)
        .peekable();
    let net = touching.peek()?.net;
    let (mut one, mut shut) = (true, false);
    for o in touching {
        one &= o.net == net;
        shut |= !has_free_side(board, drawn, o, asked.max(board.pad_clearance(o)));
    }
    net.filter(|_| one && shut)
}

/// Could a track leave `o` in the middle of one of its sides and stay `asked` away from `pad`?
fn has_free_side(board: &Board, pad: &Pad, o: &Pad, asked: Nm) -> bool {
    let (b, c) = (o.shape.bbox(o.at), o.at);
    let half = board.rules.track_width / 2;
    let sides = [
        Point::new(b.min.x, c.y),
        Point::new(b.max.x, c.y),
        Point::new(c.x, b.min.y),
        Point::new(c.x, b.max.y),
    ];
    let free = |&p: &Point| pad.shape.distance(pad.at, p) >= (asked + half) as f64;
    sides.iter().any(free)
}

/// `asked`, or the distance from `pad` to the nearest pad of another net that no track could leave
/// on any side otherwise.
fn room_around(board: &Board, pad: &Pad, asked: Nm) -> Nm {
    let near = pad.shape.bbox(pad.at).inflate(asked);
    board
        .pads
        .iter()
        .filter(|o| o.net.is_some() && o.net != pad.net)
        .filter(|o| o.layers.iter().any(|l| pad.layers.contains(l)))
        .filter(|o| {
            let b = o.shape.bbox(o.at);
            b.min.x < near.max.x
                && near.min.x < b.max.x
                && b.min.y < near.max.y
                && near.min.y < b.max.y
        })
        .filter(|o| !has_free_side(board, pad, o, asked))
        .map(|o| pad_gap(pad, o).max(0.0) as Nm)
        .fold(asked, Nm::min)
}
