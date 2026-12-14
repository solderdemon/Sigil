//! Optimisation by restarts: route the same board several times with different net
//! orders (and, on the CPU, with and without a bend cost) and keep the best result.
//!
//! PathFinder's outcome depends on the order nets are routed in: on z80 the via count
//! moves by ±15 % with tie-breaking alone (ROADMAP log, 2026-12-13). Restarts turn that
//! noise into a search: every attempt is independent, so a front-end can run them in
//! parallel (the CLI uses threads; this crate has none, to stay wasm-compatible) and pick
//! the winner with [`sigil_core::quality::best`].

use crate::RouteOptions;

/// Options of `n` attempts starting from `base`. Attempt 0 is `base` itself, so an
/// optimised run is never worse than a plain one. Later attempts use seeds `1, 2, …`
/// (offset by `base.seed`); with `bend` (the solver supports a bend cost — CPU A*) and no
/// bend cost in `base`, every other attempt adds a bend cost of 1 (ADR-0004: fewer bends,
/// vias within the same noise).
pub fn variants(base: &RouteOptions, n: usize, bend: bool) -> Vec<RouteOptions> {
    (0..n.max(1))
        .map(|i| {
            let mut o = base.clone();
            if i > 0 {
                o.seed = base.seed.wrapping_add(i as u64);
                if bend && base.bend_cost == 0.0 && i % 2 == 1 {
                    o.bend_cost = 1.0;
                }
            }
            o
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_variant_is_the_base_and_seeds_differ() {
        let base = RouteOptions::default();
        let v = variants(&base, 4, true);
        assert_eq!(v.len(), 4);
        assert_eq!((v[0].seed, v[0].bend_cost), (0, 0.0));
        assert_eq!((v[1].seed, v[1].bend_cost), (1, 1.0));
        assert_eq!((v[2].seed, v[2].bend_cost), (2, 0.0));
        assert!(variants(&base, 3, false).iter().all(|o| o.bend_cost == 0.0));
    }
}
