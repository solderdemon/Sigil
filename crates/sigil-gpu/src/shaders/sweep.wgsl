// Batched directional sweeps (ADR-0002): exact shortest-path fields of many independent
// window problems at once. Must equal sigil_router::WindowProblem::solve_sweep.
//
// All problems' cells are concatenated: problem p owns cells [off, off + w·h·nl), local
// index l·w·h + y·w + x. One round = three dispatches:
//   relax_rows: one workgroup per (problem, layer, row): x forward, then backward;
//   relax_cols: one workgroup per (problem, layer, column): y forward, then backward;
//   relax_vias: one thread per (problem, x, y): layers up, then down (nl ≤ a few).
// Rows and columns are min-plus scans (GAMER): a cell is the operator x ↦ min(x + c, d)
// (c = cost of stepping into it, d = its distance); these compose associatively under
// saturating addition, so a workgroup scans a line in O(log n) steps. One scan gives
// exactly what the serial walk "d[k] = min(d[k], d[k-1] + c[k])" gives, so rounds — and
// the field — are those of the CPU reference.
// Step costs follow `WindowProblem::{ch, cv, cz}`: cost + direction extra of the layer
// (rows, columns), cost + via cost + via penalty (stacks), all saturating.
// Work items of one dispatch touch disjoint cells, so `dist` needs no atomics. Rounds
// repeat until a whole block of rounds changes nothing (the host reads `changed`).
//
// Dirty lines: a line (row, column or layer stack) is relaxed only if one of its cells
// was lowered by another pass since it was last relaxed (or it holds a source; the host
// sets those). A line that was relaxed is closed along itself, so skipping the others
// changes nothing: every round leaves exactly the field of the unskipped sweep, but only
// lines near the frontier are touched.

const INF: u32 = 0xffffffffu;
const WG: u32 = 64u;
// Line scans: threads per line workgroup, cells per thread, cells per tile.
const LT: u32 = 64u;
const PER: u32 = 4u;
const TILE: u32 = 256u;

struct Params {
    n_problems: u32,
    // Threads (work items) per pass, summed over problems.
    total_rows: u32,
    total_cols: u32,
    total_xys: u32,
    // Row stride of each pass when its dispatch is folded into 2-D: in workgroups for
    // rows and columns (one per line), in invocations for xys.
    stride_rows: u32,
    stride_cols: u32,
    stride_xys: u32,
    // Cells over all problems, and sources (init / seed passes).
    total_cells: u32,
    n_sources: u32,
    stride_cells: u32,
    _pad0: u32,
    _pad1: u32,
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
    via_cost: u32,
    // First entry of this problem's per-layer (horizontal, vertical) extras.
    extra_start: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var<storage, read> metas: array<Meta>;
@group(0) @binding(2) var<storage, read> cost: array<u32>;
@group(0) @binding(3) var<storage, read> via_penalty: array<u32>;
@group(0) @binding(4) var<storage, read> extras: array<vec2<u32>>;
@group(0) @binding(5) var<storage, read_write> dist: array<u32>;
@group(0) @binding(6) var<storage, read_write> changed: atomic<u32>;
// Dirty flags of every work item: rows, then columns, then stacks (`row_flag` & co.).
// One buffer, so the kernel stays within eight storage buffers (the WebGPU default).
@group(0) @binding(7) var<storage, read_write> dirty: array<atomic<u32>>;
// Per source: cell, its row, column and stack (work item indices).
@group(0) @binding(8) var<storage, read> sources: array<vec4<u32>>;

fn row_flag(t: u32) -> u32 {
    return t;
}

fn col_flag(t: u32) -> u32 {
    return p.total_rows + t;
}

fn xy_flag(t: u32) -> u32 {
    return p.total_rows + p.total_cols + t;
}

// Cell (l, y, x) of problem `m` was lowered by a pass of `kind`: mark the other two lines
// through it.
fn mark(m: Meta, kind: u32, l: u32, y: u32, x: u32) {
    if (kind != 0u) {
        atomicStore(&dirty[row_flag(m.rows_start + l * m.h + y)], 1u);
    }
    if (kind != 1u) {
        atomicStore(&dirty[col_flag(m.cols_start + l * m.w + x)], 1u);
    }
    if (kind != 2u) {
        atomicStore(&dirty[xy_flag(m.xys_start + y * m.w + x)], 1u);
    }
}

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

// d[to] = min(d[to], d[from] + c); returns whether d[to] dropped.
fn relax(src: u32, dst: u32, c: u32) -> bool {
    let df = dist[src];
    if (df == INF) {
        return false;
    }
    let nd = sadd(df, c);
    if (nd < dist[dst]) {
        dist[dst] = nd;
        return true;
    }
    return false;
}

fn via_step(m: Meta, i: u32) -> u32 {
    return sadd(sadd(cost[i], m.via_cost), via_penalty[i]);
}

// Layers up, then down, of the stack at (x, y) of problem `m` (`base` = its layer 0).
fn sweep_stack(m: Meta, base: u32, y: u32, x: u32) {
    let stride = m.w * m.h;
    var hit = false;
    for (var k = 1u; k < m.nl; k++) {
        let to = base + k * stride;
        if (relax(base + (k - 1u) * stride, to, via_step(m, to))) {
            mark(m, 2u, k, y, x);
            hit = true;
        }
    }
    for (var k = m.nl - 1u; k > 0u; k--) {
        let to = base + (k - 1u) * stride;
        if (relax(base + k * stride, to, via_step(m, to))) {
            mark(m, 2u, k - 1u, y, x);
            hit = true;
        }
    }
    if (hit) {
        atomicStore(&changed, 1u);
    }
}

fn sadd(a: u32, b: u32) -> u32 {
    return select(a + b, INF, a > INF - b);
}

// The operator x ↦ min(x + a, b); `then(f, g)` = g ∘ f. Identity: (0, INF).
fn then(f: vec2<u32>, g: vec2<u32>) -> vec2<u32> {
    return vec2<u32>(sadd(f.x, g.x), min(sadd(f.y, g.x), g.y));
}

fn apply(f: vec2<u32>, x: u32) -> u32 {
    return min(sadd(x, f.x), f.y);
}

var<workgroup> scan: array<vec2<u32>, LT>;
// base, stride, len, kind of this workgroup's line.
var<workgroup> line: vec4<u32>;
var<workgroup> line_hit: atomic<u32>;
// Whether this workgroup's line is dirty; its problem, layer and fixed coordinate.
var<workgroup> line_go: u32;
var<workgroup> line_meta: Meta;
var<workgroup> line_fix: vec2<u32>;
// Direction extra of the line's layer.
var<workgroup> line_add: u32;

// One direction over the line: position q of the walk is cell `base + pos·stride` with
// pos = q, or len - 1 - q when `rev`. Returns whether this thread lowered a distance.
fn scan_line(lid: u32, info: vec4<u32>, rev: bool) -> bool {
    let base = info.x;
    let stride = info.y;
    let len = info.z;
    let kind = info.w;
    let add = line_add;
    var hit = false;
    var carry = INF; // distance of the cell before this tile
    for (var start = 0u; start < len; start += TILE) {
        // This thread's cells: a serial scan of PER operators.
        var cs: array<u32, PER>;
        var ds: array<u32, PER>;
        var f = vec2<u32>(0u, INF);
        for (var k = 0u; k < PER; k++) {
            let q = start + lid * PER + k;
            cs[k] = 0u;
            ds[k] = INF;
            if (q < len) {
                let pos = select(q, len - 1u - q, rev);
                let i = base + pos * stride;
                cs[k] = sadd(cost[i], add);
                ds[k] = dist[i];
            }
            f = then(f, vec2<u32>(cs[k], ds[k]));
        }
        // Inclusive scan of the threads' operators (Hillis–Steele).
        scan[lid] = f;
        workgroupBarrier();
        for (var off = 1u; off < LT; off <<= 1u) {
            var prev = vec2<u32>(0u, INF);
            if (lid >= off) {
                prev = scan[lid - off];
            }
            workgroupBarrier();
            if (lid >= off) {
                scan[lid] = then(prev, scan[lid]);
            }
            workgroupBarrier();
        }
        var before = vec2<u32>(0u, INF);
        if (lid > 0u) {
            before = scan[lid - 1u];
        }
        let total = scan[LT - 1u];
        workgroupBarrier(); // `scan` is rewritten by the next tile
        var v = apply(before, carry);
        for (var k = 0u; k < PER; k++) {
            let q = start + lid * PER + k;
            if (q < len) {
                v = min(sadd(v, cs[k]), ds[k]);
                if (v < ds[k]) {
                    let pos = select(q, len - 1u - q, rev);
                    dist[base + pos * stride] = v;
                    hit = true;
                    // Rows: pos = x, fixed y. Columns: pos = y, fixed x.
                    if (kind == 0u) {
                        mark(line_meta, 0u, line_fix.x, line_fix.y, pos);
                    } else {
                        mark(line_meta, 1u, line_fix.x, pos, line_fix.y);
                    }
                }
            }
        }
        carry = apply(total, carry);
    }
    return hit;
}

// Forward then backward scan of one line; thread 0 has put it in `line`.
fn relax_line(lid: u32) {
    if (workgroupUniformLoad(&line_go) == 0u) {
        return;
    }
    let info = workgroupUniformLoad(&line);
    var hit = scan_line(lid, info, false);
    // The backward scan reads what other threads of the workgroup wrote.
    storageBarrier();
    workgroupBarrier();
    hit = scan_line(lid, info, true) || hit;
    if (hit) {
        atomicStore(&line_hit, 1u);
    }
    workgroupBarrier();
    if (lid == 0u && atomicLoad(&line_hit) != 0u) {
        atomicStore(&changed, 1u);
    }
}

@compute @workgroup_size(LT)
fn relax_rows(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let t = wid.y * p.stride_rows + wid.x;
    if (t >= p.total_rows) {
        return;
    }
    if (lid == 0u) {
        let m = metas[problem_of(t, 0u)];
        let r = t - m.rows_start;
        let l = r / m.h;
        let y = r % m.h;
        line = vec4<u32>(m.off + l * m.w * m.h + y * m.w, 1u, m.w, 0u);
        line_meta = m;
        line_fix = vec2<u32>(l, y);
        line_add = extras[m.extra_start + l].x;
        line_go = atomicExchange(&dirty[row_flag(t)], 0u);
        atomicStore(&line_hit, 0u);
    }
    relax_line(lid);
}

@compute @workgroup_size(LT)
fn relax_cols(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let t = wid.y * p.stride_cols + wid.x;
    if (t >= p.total_cols) {
        return;
    }
    if (lid == 0u) {
        let m = metas[problem_of(t, 1u)];
        let r = t - m.cols_start;
        let l = r / m.w;
        let x = r % m.w;
        line = vec4<u32>(m.off + l * m.w * m.h + x, m.w, m.h, 1u);
        line_meta = m;
        line_fix = vec2<u32>(l, x);
        line_add = extras[m.extra_start + l].y;
        line_go = atomicExchange(&dirty[col_flag(t)], 0u);
        atomicStore(&line_hit, 0u);
    }
    relax_line(lid);
}

@compute @workgroup_size(WG)
fn relax_vias(@builtin(global_invocation_id) gid: vec3<u32>) {
    let t = gid.y * p.stride_xys + gid.x;
    if (t >= p.total_xys) {
        return;
    }
    if (atomicExchange(&dirty[xy_flag(t)], 0u) == 0u) {
        return;
    }
    let m = metas[problem_of(t, 2u)];
    let r = t - m.xys_start;
    sweep_stack(m, m.off + r, r / m.w, r % m.w);
}

// Before the first round: every distance INF (the dirty flags are cleared by the host).
@compute @workgroup_size(WG)
fn init(@builtin(global_invocation_id) gid: vec3<u32>) {
    let t = gid.y * p.stride_cells + gid.x;
    if (t < p.total_cells) {
        dist[t] = INF;
    }
}

// Then: sources at 0, their lines dirty.
@compute @workgroup_size(WG)
fn seed(@builtin(global_invocation_id) gid: vec3<u32>) {
    let t = gid.x;
    if (t < p.n_sources) {
        let s = sources[t];
        dist[s.x] = 0u;
        atomicStore(&dirty[row_flag(s.y)], 1u);
        atomicStore(&dirty[col_flag(s.z)], 1u);
        atomicStore(&dirty[xy_flag(s.w)], 1u);
    }
}
