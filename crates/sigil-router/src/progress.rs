//! What a running route reports, and how a front-end ends it early (ADR-0019).

use std::ops::ControlFlow;

/// What the router is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stage {
    /// PathFinder iterations: nets share copper at a rising price until nobody does.
    Negotiation,
    /// Connections given up to conflicts are looked for again.
    Salvage,
    /// Fewer vias and shorter paths, net by net.
    Cleanup,
    /// Fewer vias by moves that push other nets aside.
    Pushing,
}

impl Stage {
    /// Stable name for logs and JSON.
    pub fn name(self) -> &'static str {
        match self {
            Stage::Negotiation => "negotiation",
            Stage::Salvage => "salvage",
            Stage::Cleanup => "cleanup",
            Stage::Pushing => "pushing",
        }
    }
}

/// Where a running route is. Stages can come more than once (boards with planes), and how
/// many passes are still to come is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub stage: Stage,
    /// Iteration or pass within the stage, from 0.
    pub pass: u32,
    /// Nets or moves of this pass that are done, and all of them.
    pub done: usize,
    pub total: usize,
    /// Connections without a path so far.
    pub open: usize,
    /// Nets in conflict after the last iteration; 0 after the negotiation.
    pub conflicts: usize,
    pub vias: usize,
}

/// Called often while a board is routed (after every batch of nets or moves).
/// [`ControlFlow::Break`] ends the route early, but not without a result: the copper found so
/// far is brought into a state without conflicts and returned, with
/// [`RouteResult::stopped`](crate::RouteResult::stopped) set.
pub type Watch = Box<dyn FnMut(&Progress) -> ControlFlow<()>>;
