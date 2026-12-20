// One relaxation step of the multi-source shortest path on the routing grid.
// Must match the cost model of sigil_router::solver::step_cost exactly.

const INF: u32 = 0xffffffffu;
const NO_OWNER: u32 = 0xffffffffu;
const WG: u32 = 256u;

struct Params {
    nx: u32,
    ny: u32,
    nl: u32,
    net: u32,
    via_cost: u32,
    // Row stride (in invocations) when the dispatch is folded into 2-D.
    stride: u32,
    // Search window, inclusive cell box (WaveRequest::window).
    win_x0: u32,
    win_y0: u32,
    win_x1: u32,
    win_y1: u32,
    diagonal: u32,
    _pad1: u32,
}

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var<storage, read> cost: array<u32>;
@group(0) @binding(2) var<storage, read> owner: array<u32>;
@group(0) @binding(3) var<storage, read_write> dist: array<atomic<u32>>;
@group(0) @binding(4) var<storage, read_write> changed: atomic<u32>;
@group(0) @binding(5) var<storage, read> via_penalty: array<u32>;
// Extra cost of an in-plane step per layer: [2l] horizontal, [2l + 1] vertical.
@group(0) @binding(6) var<storage, read> dir_extra: array<u32>;
// Extra cost of a 45° step per layer.
@group(0) @binding(7) var<storage, read> diag_extra: array<u32>;

fn sat_add(a: u32, b: u32) -> u32 {
    return select(a + b, INF, a > INF - b);
}

fn passable(j: u32) -> bool {
    let o = owner[j];
    return cost[j] != INF && (o == NO_OWNER || o == p.net);
}

fn diag_cost(c: u32) -> u32 {
    if (c == INF) {
        return INF;
    }
    return sat_add(c, (c / 70u) * 29u + ((c % 70u) * 29u) / 70u);
}

fn relax(best: u32, n: u32, step: u32) -> u32 {
    let dn = atomicLoad(&dist[n]);
    if (dn == INF || dn > INF - step) {
        return best;
    }
    return min(best, dn + step);
}

@compute @workgroup_size(WG)
fn relax_step(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.y * p.stride + gid.x;
    let plane = p.nx * p.ny;
    if (i >= plane * p.nl) {
        return;
    }
    let c = cost[i];
    let o = owner[i];
    if (c == INF || (o != NO_OWNER && o != p.net)) {
        return;
    }

    let l = i / plane;
    let r = i % plane;
    let x = r % p.nx;
    let y = r / p.nx;
    // Outside the window: impassable, stays INF (sources there are not seeded).
    if (x < p.win_x0 || x > p.win_x1 || y < p.win_y0 || y > p.win_y1) {
        return;
    }

    var best = atomicLoad(&dist[i]);
    let ch = sat_add(c, dir_extra[2u * l]);
    let cv = sat_add(c, dir_extra[2u * l + 1u]);
    if (x > 0u)        { best = relax(best, i - 1u, ch); }
    if (x + 1u < p.nx) { best = relax(best, i + 1u, ch); }
    if (y > 0u)        { best = relax(best, i - p.nx, cv); }
    if (y + 1u < p.ny) { best = relax(best, i + p.nx, cv); }
    if (p.diagonal != 0u) {
        let cd = sat_add(diag_cost(c), diag_extra[l]);
        let w = x > 0u;
        let e = x + 1u < p.nx;
        let n = y > 0u;
        let s = y + 1u < p.ny;
        if (w && n && passable(i - 1u) && passable(i - p.nx)) {
            best = relax(best, i - p.nx - 1u, cd);
        }
        if (e && n && passable(i + 1u) && passable(i - p.nx)) {
            best = relax(best, i - p.nx + 1u, cd);
        }
        if (w && s && passable(i - 1u) && passable(i + p.nx)) {
            best = relax(best, i + p.nx - 1u, cd);
        }
        if (e && s && passable(i + 1u) && passable(i + p.nx)) {
            best = relax(best, i + p.nx + 1u, cd);
        }
    }
    // Saturating, exactly like sigil_router::solver::step_cost.
    let vc = sat_add(sat_add(c, p.via_cost), via_penalty[i]);
    if (vc != INF) {
        if (l > 0u)        { best = relax(best, i - plane, vc); }
        if (l + 1u < p.nl) { best = relax(best, i + plane, vc); }
    }

    let old = atomicMin(&dist[i], best);
    if (best < old) {
        atomicStore(&changed, 1u);
    }
}
