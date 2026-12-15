//! Parallel PathFinder support (ADR-0006): what a front-end provides to route the nets
//! of a batch at once, without this crate spawning threads (it must stay
//! wasm-compatible).
//!
//! In a Jacobi batch (`RouteOptions::batch > 1`) every net is routed against the same
//! snapshot minus its own copper, so the nets are independent: workers with their own
//! copy of the congestion state route them at the same time, and the router commits the
//! results in batch order. The output is exactly that of the one-thread batch loop.

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use crate::{CellIdx, DistanceField, RouteError, RoutingGrid, WaveRequest, WavefrontSolver};

/// Runs a batch of independent tasks, possibly on several threads, and returns when all
/// are done. Implemented by front-ends (the CLI uses scoped threads).
pub trait Executor: Sync {
    /// How many tasks it runs at once (the router makes this many workers).
    fn threads(&self) -> usize;
    fn run<'a>(&self, tasks: Vec<Box<dyn FnOnce() + Send + 'a>>);
}

/// Runs tasks one after another on the calling thread (tests, wasm).
#[derive(Debug, Clone, Copy)]
pub struct Sequential(pub usize);

impl Executor for Sequential {
    fn threads(&self) -> usize {
        self.0
    }

    fn run<'a>(&self, tasks: Vec<Box<dyn FnOnce() + Send + 'a>>) {
        for t in tasks {
            t();
        }
    }
}

/// A blocking solver that can run on another thread.
pub trait SyncSolver: Send {
    fn solve_sync(&mut self, grid: &RoutingGrid, req: &WaveRequest) -> DistanceField;
    /// See [`WavefrontSolver::solve_more`].
    fn solve_more_sync(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
        field: DistanceField,
        added: &[CellIdx],
    ) -> DistanceField {
        let _ = added;
        self.recycle(field);
        self.solve_sync(grid, req)
    }
    fn recycle(&mut self, field: DistanceField);
}

/// Wraps a [`SyncSolver`] as a [`WavefrontSolver`].
pub(crate) struct Fork<'a> {
    pub inner: &'a mut dyn SyncSolver,
}

impl WavefrontSolver for Fork<'_> {
    fn name(&self) -> &str {
        "fork"
    }

    fn solve(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
    ) -> impl Future<Output = Result<DistanceField, RouteError>> {
        let field = self.inner.solve_sync(grid, req);
        async move { Ok(field) }
    }

    fn solve_more(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
        field: DistanceField,
        added: &[CellIdx],
    ) -> impl Future<Output = Result<DistanceField, RouteError>> {
        let field = self.inner.solve_more_sync(grid, req, field, added);
        async move { Ok(field) }
    }

    fn recycle(&mut self, field: DistanceField) {
        self.inner.recycle(field);
    }
}

/// Drive a future whose every await is already ready (searches of a [`SyncSolver`]).
pub(crate) fn block_ready<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    match f.as_mut().poll(&mut cx) {
        Poll::Ready(v) => v,
        Poll::Pending => unreachable!("a synchronous solver never suspends"),
    }
}
