//! `--remote`: another program, such as the KiCad plugin, runs `sigil`, shows its progress and can stop it.

use std::{
    io::{BufRead, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use sigil_core::{Board, LayerId, NetId, Point, drc::DrcReport};
use sigil_router::{Progress, RouteResult};

/// Reports come after every batch of moves; more than this is of no use to anybody.
const PAUSE: Duration = Duration::from_millis(100);

#[derive(Default)]
pub struct Remote {
    stopped: AtomicBool,
    last: Mutex<Option<Instant>>,
}

impl Remote {
    /// Wait for the word to stop, on a thread of its own. The end of stdin counts, too: the program
    /// at the other end is gone.
    pub fn listen() -> Arc<Self> {
        let remote = Arc::new(Self::default());
        let to_stop = remote.clone();
        std::thread::spawn(move || {
            let _ = std::io::stdin().lock().read_line(&mut String::new());
            to_stop.stopped.store(true, Ordering::Relaxed);
        });
        remote
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    pub fn progress(&self, p: &Progress) {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < PAUSE) {
            return;
        }
        *last = Some(Instant::now());
        print(&json!({ "progress": {
            "stage": p.stage.name(),
            "pass": p.pass,
            "done": p.done,
            "total": p.total,
            "open": p.open,
            "conflicts": p.conflicts,
            "vias": p.vias,
        }}));
    }
}

/// The copper that the route added, in nm, with layers and nets by name.
pub fn print_result(board: &Board, res: &RouteResult, report: &DrcReport) {
    let at = |p: Point| json!([p.x, p.y]);
    let net = |n: NetId| board.net(n).map(|n| n.name.as_str());
    let layer = |l: LayerId| board.layers.iter().find(|o| o.id == l).map(|l| &l.name);
    let tracks = res.tracks.iter().map(|t| {
        json!({
            "start": at(t.start),
            "end": at(t.end),
            "width": t.width,
            "layer": layer(t.layer),
            "net": net(t.net),
        })
    });
    let vias = res.vias.iter().map(|v| {
        json!({
            "at": at(v.at),
            "diameter": v.diameter,
            "drill": v.drill,
            "from": layer(v.from),
            "to": layer(v.to),
            "net": net(v.net),
        })
    });
    print(&json!({ "result": {
        "tracks": tracks.collect::<Vec<_>>(),
        "vias": vias.collect::<Vec<_>>(),
        "unrouted": res.failed.iter().filter_map(|&n| net(n)).collect::<Vec<_>>(),
        "unconnected": report.unconnected,
        "violations": report.violations.len(),
        "stopped": res.stopped,
        // Only of a selection: its connections, how many of them are open, and how many of them were
        // made by pours that the new tracks cut.
        "selected": res.selected.map(|s| {
            json!({ "connections": s.connections, "open": s.open, "cut": s.cut })
        }),
    }}));
}

/// A closed pipe is no reason to fail: whoever listened is gone, and the result is in the file.
fn print(value: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{value}").and_then(|()| out.flush());
}
