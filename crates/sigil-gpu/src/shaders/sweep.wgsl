// Batched directional sweeps (ADR-0002): exact shortest-path fields of many independent
// window problems at once. Must equal sigil_router::WindowProblem::solve_sweep.
//
// All problems' cells are concatenated: problem p owns cells [off, off + w·h·nl), local
// index l·w·h + y·w + x. One round = three dispatches:
//   relax_rows: one thread per (problem, layer, row): sweep x forward, then backward;
//   relax_cols: one thread per (problem, layer, column): sweep y forward, then backward;
//   relax_vias: one thread per (problem, x, y): sweep layers up, then down.
// Threads of one dispatch touch disjoint cells, so `dist` needs no atomics. Rounds repeat
// until a whole block of rounds changes nothing (the host reads `changed`).

const INF: u32 = 0xffffffffu;
const WG: u32 = 64u;

struct Params {
    n_problems: u32,
    // Threads (work items) per pass, summed over problems.
    total_rows: u32,
    total_cols: u32,
    total_xys: u32,
    // Row stride (in invocations) of each pass when its dispatch is folded into 2-D.
    stride_rows: u32,
    stride_cols: u32,
    stride_xys: u32,
    _pad: u32,
}

struct Meta {
    off: u32,
    w: u32,
    h: u32,
    nl: u32,
    // Prefix sums of work items per pass: first item of this problem.
    rows_start: u32,
    cols_start: u32,
    xys_start: u32,
    _pad: u32,
}

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var<storage, read> metas: array<Meta>;
@group(0) @binding(2) var<storage, read> ch: array<u32>;
@group(0) @binding(3) var<storage, read> cv: array<u32>;
@group(0) @binding(4) var<storage, read> cz: array<u32>;
@group(0) @binding(5) var<storage, read_write> dist: array<u32>;
@group(0) @binding(6) var<storage, read_write> changed: atomic<u32>;

// Problem owning work item `t` of a pass (kind 0 rows, 1 cols, 2 xys): last start <= t.
fn problem_of(t: u32, kind: u32) -> u32 {
    var lo = 0u;
    var hi = p.n_problems;
    while (hi - lo > 1u) {
        let mid = (lo + hi) / 2u;
        let m = metas[mid];
        var s = m.rows_start;
        if (kind == 1u) { s = m.cols_start; }
        if (kind == 2u) { s = m.xys_start; }
        if (s <= t) { lo = mid; } else { hi = mid; }
    }
    return lo;
}

fn cost(kind: u32, i: u32) -> u32 {
    if (kind == 0u) { return ch[i]; }
    if (kind == 1u) { return cv[i]; }
    return cz[i];
}

// d[to] = min(d[to], d[from] + c[to]); returns whether d[to] dropped.
fn relax(src: u32, dst: u32, kind: u32) -> bool {
    let df = dist[src];
    if (df == INF) {
        return false;
    }
    let c = cost(kind, dst);
    let nd = select(df + c, INF, df > INF - c);
    if (nd < dist[dst]) {
        dist[dst] = nd;
        return true;
    }
    return false;
}

// Forward then backward along `len` cells starting at `base` with `stride`.
fn sweep_line(base: u32, stride: u32, len: u32, kind: u32) {
    var hit = false;
    for (var k = 1u; k < len; k++) {
        hit = relax(base + (k - 1u) * stride, base + k * stride, kind) || hit;
    }
    for (var k = len - 1u; k > 0u; k--) {
        hit = relax(base + k * stride, base + (k - 1u) * stride, kind) || hit;
    }
    if (hit) {
        atomicStore(&changed, 1u);
    }
}

@compute @workgroup_size(WG)
fn relax_rows(@builtin(global_invocation_id) gid: vec3<u32>) {
    let t = gid.y * p.stride_rows + gid.x;
    if (t >= p.total_rows) {
        return;
    }
    let m = metas[problem_of(t, 0u)];
    let r = t - m.rows_start;
    let l = r / m.h;
    let y = r % m.h;
    sweep_line(m.off + l * m.w * m.h + y * m.w, 1u, m.w, 0u);
}

@compute @workgroup_size(WG)
fn relax_cols(@builtin(global_invocation_id) gid: vec3<u32>) {
    let t = gid.y * p.stride_cols + gid.x;
    if (t >= p.total_cols) {
        return;
    }
    let m = metas[problem_of(t, 1u)];
    let r = t - m.cols_start;
    let l = r / m.w;
    let x = r % m.w;
    sweep_line(m.off + l * m.w * m.h + x, m.w, m.h, 1u);
}

@compute @workgroup_size(WG)
fn relax_vias(@builtin(global_invocation_id) gid: vec3<u32>) {
    let t = gid.y * p.stride_xys + gid.x;
    if (t >= p.total_xys) {
        return;
    }
    let m = metas[problem_of(t, 2u)];
    let r = t - m.xys_start;
    sweep_line(m.off + r, m.w * m.h, m.nl, 2u);
}
