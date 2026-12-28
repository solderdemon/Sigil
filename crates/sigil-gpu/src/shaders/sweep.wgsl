// Batched directional sweeps (ADR-0002): exact shortest-path fields of many independent
// window problems at once. Must equal sigil_router::WindowProblem::solve_sweep.
//
// All problems' cells are concatenated: problem p owns cells [off, off + w·h·nl), local
// index l·w·h + y·w + x. One round = three (or five, with 45° steps) relaxation passes,
// each followed by `sync_best` when goal-directed pruning is active:
//   relax_rows: one workgroup per (problem, layer, row): x forward, then backward;
//   relax_cols: one workgroup per (problem, layer, column): y forward, then backward;
//   relax_diag1 / relax_diag2 (optional): 45° diagonals;
//   relax_vias: one thread per 32 (x, y) stacks of a problem: layers up, then down.
//
// Short or interval-trimmed lines (len <= SERIAL_MAX) are walked serially by thread 0
// with zero barriers; longer lines use workgroup min-plus prefix scans (GAMER).
//
// Bounded sweeps: when a problem has `n_boxes > 0`, thread 0 loads its target boxes and
// layer detour ways into workgroup memory, trims rows and columns to the sub-interval
// `[lo, hi]` where `h <= best_cur[prob]` can hold, and rejects any relaxation with
// `nd + h > best_cur[prob]`. Lowering a target cell updates `best_next[prob]`, which
// `sync_best` promotes to `best_cur[prob]` between passes — deterministic and cell-for-cell
// identical to `WindowProblem::solve_sweep`.

const INF: u32 = 0xffffffffu;
const WG: u32 = 64u;
const LT: u32 = 32u;
const PER: u32 = 8u;
const TILE: u32 = 256u;
const SERIAL_MAX: u32 = 48u;
const MAX_BOXES: u32 = 16u;
const MAX_CACHED_WAYS: u32 = 4u;

struct Params {
    n_problems: u32,
    total_rows: u32,
    total_cols: u32,
    total_xys: u32,
    stride_rows: u32,
    stride_cols: u32,
    stride_xys: u32,
    total_cells: u32,
    n_sources: u32,
    stride_cells: u32,
    total_diags: u32,
    stride_diags: u32,
    stride_sources: u32,
    contiguous_init: u32,
    _pad2: u32,
}

struct Meta {
    off: u32,
    w: u32,
    h: u32,
    nl: u32,
    rows_start: u32,
    cols_start: u32,
    xys_start: u32,
    via_cost: u32,
    extra_start: u32,
    diags_start: u32,
    diagonal: u32,
    n_boxes: u32,
    unit: u32,
    diag_unit: u32,
    boxes_start: u32,
    target_start: u32,
    target_len: u32,
    cell_start: u32,
    cap: u32,
    _pad1: u32,
}

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var<storage, read> metas: array<Meta>;
@group(0) @binding(2) var<storage, read> cost: array<u32>;
@group(0) @binding(3) var<storage, read> via_penalty: array<u32>;
@group(0) @binding(4) var<storage, read> extras: array<vec4<u32>>;
@group(0) @binding(5) var<storage, read_write> dist: array<u32>;
// `state[0]` = round_changed; `state[1]` = active;
// `state[2 + prob]` = best_cur[prob]; `state[2 + n_problems + prob]` = best_next[prob].
@group(0) @binding(6) var<storage, read_write> state: array<atomic<u32>>;
// Dirty flags of every work item: rows, columns, stacks, diag1, diag2.
@group(0) @binding(7) var<storage, read_write> dirty: array<atomic<u32>>;
// First `n_sources` entries: (global_cell, problem_index, local_cell, is_target).
// Remaining entries: sorted local target cell lists (4 per vec4<u32>).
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

fn diag1_flag(t: u32) -> u32 {
    return p.total_rows + p.total_cols + p.total_xys + t;
}

fn diag2_flag(t: u32) -> u32 {
    return p.total_rows + p.total_cols + p.total_xys + p.total_diags + t;
}

fn sadd(a: u32, b: u32) -> u32 {
    return select(a + b, INF, a > INF - b);
}

fn vec4_lane(v: vec4<u32>, lane: u32) -> u32 {
    return select(select(v.x, v.y, lane == 1u), select(v.z, v.w, lane == 3u), lane >= 2u);
}

// Binary search this problem's sorted local target list (packed 4 per `vec4<u32>` in
// `sources` starting at word offset `m.target_start`). Only called when `h == 0`.
fn is_target(m: Meta, local_i: u32) -> bool {
    if (m.target_len == 0u) {
        return false;
    }
    var lo = 0u;
    var hi = m.target_len;
    while (lo < hi) {
        let mid = (lo + hi) >> 1u;
        let word_idx = m.target_start + mid;
        let val = vec4_lane(sources[word_idx >> 2u], word_idx & 3u);
        if (val < local_i) {
            lo = mid + 1u;
        } else if (val > local_i) {
            hi = mid;
        } else {
            return true;
        }
    }
    return false;
}

fn base_dist(unit: u32, diag_unit: u32, dx: u32, dy: u32) -> u32 {
    if (diag_unit == 0u) {
        return (dx + dy) * unit;
    }
    let lo = min(dx, dy);
    let hi = max(dx, dy);
    return (hi - lo) * unit + lo * diag_unit;
}

fn max_ortho_span(unit: u32, diag_unit: u32, fixed: u32, budget: u32) -> u32 {
    if (diag_unit == 0u) {
        return (budget - fixed * unit) / unit;
    }
    let diag_fixed = fixed * diag_unit;
    if (budget >= diag_fixed) {
        return fixed + (budget - diag_fixed) / unit;
    }
    if (diag_unit > unit) {
        return (budget - fixed * unit) / (diag_unit - unit);
    }
    return fixed;
}

// Cell (l, y, x) of problem `m` was lowered by a pass of `kind`: mark the other lines
// through it (`kind = 99u` marks all lines, used by `seed`).
fn mark(m: Meta, kind: u32, l: u32, y: u32, x: u32) {
    if (kind != 0u) {
        let f = row_flag(m.rows_start + l * m.h + y);
        if (atomicLoad(&dirty[f]) == 0u) {
            atomicStore(&dirty[f], 1u);
        }
    }
    if (kind != 1u) {
        let f = col_flag(m.cols_start + l * m.w + x);
        if (atomicLoad(&dirty[f]) == 0u) {
            atomicStore(&dirty[f], 1u);
        }
    }
    if (kind != 2u) {
        let xy = y * m.w + x;
        let wf = xy_flag(m.xys_start + (xy >> 5u));
        let bit = 1u << (xy & 31u);
        if ((atomicLoad(&dirty[wf]) & bit) == 0u) {
            atomicOr(&dirty[wf], bit);
        }
    }
    if (m.diagonal != 0u) {
        let n_diag = m.w + m.h - 1u;
        if (kind != 3u) {
            let d1 = x + (m.h - 1u - y);
            let f = diag1_flag(m.diags_start + l * n_diag + d1);
            if (atomicLoad(&dirty[f]) == 0u) {
                atomicStore(&dirty[f], 1u);
            }
        }
        if (kind != 4u) {
            let d2 = x + y;
            let f = diag2_flag(m.diags_start + l * n_diag + d2);
            if (atomicLoad(&dirty[f]) == 0u) {
                atomicStore(&dirty[f], 1u);
            }
        }
    }
}

// Problem owning work item `t` of a pass (kind 0 rows, 1 cols, 2 xys, 3/4 diags): last start <= t.
fn problem_of(t: u32, kind: u32) -> u32 {
    var lo = 0u;
    var hi = p.n_problems;
    while (hi - lo > 1u) {
        let mid = (lo + hi) / 2u;
        let m = metas[mid];
        var s = m.rows_start;
        if (kind == 1u) { s = m.cols_start; }
        if (kind == 2u) { s = m.xys_start; }
        if (kind == 3u || kind == 4u) { s = m.diags_start; }
        if (kind == 5u) { s = m.cell_start; }
        if (s <= t) { lo = mid; } else { hi = mid; }
    }
    return lo;
}

fn via_step(m: Meta, i: u32) -> u32 {
    return sadd(sadd(cost[i], m.via_cost), via_penalty[i]);
}

fn h_global(m: Meta, x: u32, y: u32, l: u32) -> u32 {
    let pack = extras[m.extra_start + l].w;
    let w_start = pack & 0x00ffffffu;
    let nw = pack >> 24u;
    let stride = 1u + ((m.n_boxes + 3u) >> 2u);
    var out = INF;
    for (var k = 0u; k < m.n_boxes; k++) {
        let bx = extras[m.boxes_start + k];
        let dx = (max(bx.x, x) - x) + (x - min(bx.y, x));
        let dy = (max(bx.z, y) - y) + (y - min(bx.w, y));
        var more = INF;
        for (var w = 0u; w < nw; w++) {
            let base = w_start + w * stride;
            let hdr = extras[base];
            let vw = extras[base + 1u + (k >> 2u)];
            let via_c = vec4_lane(vw, k & 3u);
            more = min(more, dx * hdr.x + dy * hdr.y + via_c);
        }
        out = min(out, sadd(base_dist(m.unit, m.diag_unit, dx, dy), more));
    }
    return out;
}

fn xy_ok_global(m: Meta, x: u32, y: u32, best: u32) -> bool {
    if (m.n_boxes == 0u || best == INF || m.unit == 0u) {
        return true;
    }
    for (var k = 0u; k < m.n_boxes; k++) {
        let bx = extras[m.boxes_start + k];
        let dx = (max(bx.x, x) - x) + (x - min(bx.y, x));
        let dy = (max(bx.z, y) - y) + (y - min(bx.w, y));
        if (base_dist(m.unit, m.diag_unit, dx, dy) <= best) {
            return true;
        }
    }
    return false;
}

// Layers up, then down, of the stack at (x, y) of problem `prob` (`base` = its layer 0).
fn sweep_stack(m: Meta, prob: u32, best: u32, base: u32, y: u32, x: u32) {
    if (!xy_ok_global(m, x, y, best)) {
        return;
    }
    let stride = m.w * m.h;
    var hit = false;
    for (var k = 1u; k < m.nl; k++) {
        let src = base + (k - 1u) * stride;
        let dst = base + k * stride;
        let df = dist[src];
        if (df != INF) {
            let nd = sadd(df, via_step(m, dst));
            if (nd < dist[dst]) {
                var hv = 0u;
                if (m.n_boxes != 0u) {
                    hv = h_global(m, x, y, k);
                }
                if (m.n_boxes == 0u || sadd(nd, hv) <= best) {
                    dist[dst] = nd;
                    if (m.n_boxes != 0u && hv == 0u && is_target(m, dst - m.off)) {
                        atomicMin(&state[2u + p.n_problems + prob], nd);
                    }
                    mark(m, 2u, k, y, x);
                    hit = true;
                }
            }
        }
    }
    for (var k = m.nl - 1u; k > 0u; k--) {
        let src = base + k * stride;
        let dst = base + (k - 1u) * stride;
        let df = dist[src];
        if (df != INF) {
            let nd = sadd(df, via_step(m, dst));
            if (nd < dist[dst]) {
                var hv = 0u;
                if (m.n_boxes != 0u) {
                    hv = h_global(m, x, y, k - 1u);
                }
                if (m.n_boxes == 0u || sadd(nd, hv) <= best) {
                    dist[dst] = nd;
                    if (m.n_boxes != 0u && hv == 0u && is_target(m, dst - m.off)) {
                        atomicMin(&state[2u + p.n_problems + prob], nd);
                    }
                    mark(m, 2u, k - 1u, y, x);
                    hit = true;
                }
            }
        }
    }
    if (hit) {
        atomicStore(&state[0u], 1u);
    }
}

fn diag_cost(c: u32) -> u32 {
    if (c == INF) {
        return INF;
    }
    return sadd(c, (c / 70u) * 29u + ((c % 70u) * 29u) / 70u);
}

// The operator x ↦ min(x + a, b); `then(f, g)` = g ∘ f. Identity: (0, INF).
fn then(f: vec2<u32>, g: vec2<u32>) -> vec2<u32> {
    return vec2<u32>(sadd(f.x, g.x), min(sadd(f.y, g.x), g.y));
}

fn apply(f: vec2<u32>, x: u32) -> u32 {
    return min(sadd(x, f.x), f.y);
}

var<workgroup> scan_a: array<vec2<u32>, LT>;
var<workgroup> scan_b: array<vec2<u32>, LT>;
// base, stride, len, kind of this workgroup's line.
var<workgroup> line: vec4<u32>;
var<workgroup> line_hit: atomic<u32>;
var<workgroup> line_go: u32;
var<workgroup> line_meta: Meta;
// (layer, fixed_or_x0, lo_or_y0, prob_idx).
var<workgroup> line_fix: vec4<u32>;
var<workgroup> line_add: u32;
var<workgroup> line_best: u32;
var<workgroup> line_boxes: array<vec4<u32>, MAX_BOXES>;
var<workgroup> line_fixed_d: array<u32, MAX_BOXES>;
var<workgroup> line_ways_n: u32;
var<workgroup> line_ways_start: u32;
var<workgroup> line_way_extra: array<vec2<u32>, MAX_CACHED_WAYS>;
var<workgroup> line_way_vias: array<u32, 64>;

fn load_layer_bound(m: Meta, l: u32) {
    let pack = extras[m.extra_start + l].w;
    let w_start = pack & 0x00ffffffu;
    let nw = pack >> 24u;
    line_ways_start = w_start;
    line_ways_n = nw;
    for (var k = 0u; k < m.n_boxes; k++) {
        line_boxes[k] = extras[m.boxes_start + k];
    }
    if (nw <= MAX_CACHED_WAYS) {
        let stride = 1u + ((m.n_boxes + 3u) >> 2u);
        for (var w = 0u; w < nw; w++) {
            let base = w_start + w * stride;
            let hdr = extras[base];
            line_way_extra[w] = vec2<u32>(hdr.x, hdr.y);
            for (var k = 0u; k < m.n_boxes; k++) {
                let vw = extras[base + 1u + (k >> 2u)];
                line_way_vias[w * MAX_BOXES + k] = vec4_lane(vw, k & 3u);
            }
        }
    }
}

fn line_way_eh_ev(w: u32) -> vec2<u32> {
    if (line_ways_n <= MAX_CACHED_WAYS) {
        return line_way_extra[w];
    }
    let stride = 1u + ((line_meta.n_boxes + 3u) >> 2u);
    let hdr = extras[line_ways_start + w * stride];
    return vec2<u32>(hdr.x, hdr.y);
}

fn line_way_via(w: u32, k: u32) -> u32 {
    if (line_ways_n <= MAX_CACHED_WAYS) {
        return line_way_vias[w * MAX_BOXES + k];
    }
    let stride = 1u + ((line_meta.n_boxes + 3u) >> 2u);
    let vw = extras[line_ways_start + w * stride + 1u + (k >> 2u)];
    return vec4_lane(vw, k & 3u);
}

fn h_line(m: Meta, x: u32, y: u32) -> u32 {
    let kind = line.w;
    if (m.n_boxes == 1u && m.diag_unit == 0u && kind < 2u) {
        let bx = line_boxes[0u];
        var dx: u32;
        var dy: u32;
        if (kind == 0u) {
            dx = (max(bx.x, x) - x) + (x - min(bx.y, x));
            dy = line_fixed_d[0u];
        } else {
            dx = line_fixed_d[0u];
            dy = (max(bx.z, y) - y) + (y - min(bx.w, y));
        }
        var more = INF;
        let nw = line_ways_n;
        for (var w = 0u; w < nw; w++) {
            let ev = line_way_eh_ev(w);
            more = min(more, dx * ev.x + dy * ev.y + line_way_via(w, 0u));
        }
        return sadd((dx + dy) * m.unit, more);
    }
    var out = INF;
    let nw = line_ways_n;
    for (var k = 0u; k < m.n_boxes; k++) {
        let bx = line_boxes[k];
        var dx: u32;
        var dy: u32;
        if (kind == 0u) {
            dx = (max(bx.x, x) - x) + (x - min(bx.y, x));
            dy = line_fixed_d[k];
        } else if (kind == 1u) {
            dx = line_fixed_d[k];
            dy = (max(bx.z, y) - y) + (y - min(bx.w, y));
        } else {
            dx = (max(bx.x, x) - x) + (x - min(bx.y, x));
            dy = (max(bx.z, y) - y) + (y - min(bx.w, y));
        }
        var more = INF;
        for (var w = 0u; w < nw; w++) {
            let ev = line_way_eh_ev(w);
            more = min(more, dx * ev.x + dy * ev.y + line_way_via(w, k));
        }
        out = min(out, sadd(base_dist(m.unit, m.diag_unit, dx, dy), more));
    }
    return out;
}

fn line_cell(info: vec4<u32>, pos: u32) -> u32 {
    if (info.w == 4u) {
        return info.x + (line_fix.z - pos) * line_meta.w + (line_fix.y + pos);
    }
    return info.x + pos * info.y;
}

fn line_xy(kind: u32, pos: u32) -> vec2<u32> {
    if (kind == 0u) {
        return vec2<u32>(line_fix.z + pos, line_fix.y);
    }
    if (kind == 1u) {
        return vec2<u32>(line_fix.y, line_fix.z + pos);
    }
    if (kind == 3u) {
        return vec2<u32>(line_fix.y + pos, line_fix.z + pos);
    }
    return vec2<u32>(line_fix.y + pos, line_fix.z - pos);
}

fn line_step_cost(kind: u32, i: u32, q: u32, rev: bool, w: u32, add: u32) -> u32 {
    if (kind < 3u) {
        return sadd(cost[i], add);
    }
    if (q == 0u) {
        return 0u;
    }
    var c1: u32;
    var c2: u32;
    if (kind == 3u) {
        if (!rev) {
            c1 = cost[i - 1u];
            c2 = cost[i - w];
        } else {
            c1 = cost[i + 1u];
            c2 = cost[i + w];
        }
    } else {
        if (!rev) {
            c1 = cost[i - 1u];
            c2 = cost[i + w];
        } else {
            c1 = cost[i + 1u];
            c2 = cost[i - w];
        }
    }
    if (c1 == INF || c2 == INF) {
        return INF;
    }
    return sadd(diag_cost(cost[i]), add);
}

fn accept_line_cell(m: Meta, kind: u32, pos: u32, cell: u32, v: u32) -> bool {
    let xy = line_xy(kind, pos);
    var hv = 0u;
    if (m.n_boxes != 0u) {
        hv = h_line(m, xy.x, xy.y);
        if (sadd(v, hv) > line_best) {
            return false;
        }
    }
    dist[cell] = v;
    mark(m, kind, line_fix.x, xy.y, xy.x);
    if (m.n_boxes != 0u && hv == 0u && is_target(m, cell - m.off)) {
        atomicMin(&state[2u + p.n_problems + line_fix.w], v);
    }
    return true;
}

// Fast barrier-free serial walk by thread 0 for short / trimmed lines.
fn walk_line_serial(info: vec4<u32>, rev: bool) -> bool {
    let len = info.z;
    let kind = info.w;
    let m = line_meta;
    let add = line_add;
    var hit = false;
    var v = INF;
    for (var q = 0u; q < len; q++) {
        let pos = select(q, len - 1u - q, rev);
        let i = line_cell(info, pos);
        let d_cur = dist[i];
        let cs = line_step_cost(kind, i, q, rev, m.w, add);
        let cand = min(sadd(v, cs), d_cur);
        v = cand;
        if (cand < d_cur) {
            if (accept_line_cell(m, kind, pos, i, cand)) {
                hit = true;
            }
        }
    }
    return hit;
}

// One direction over the line: position q of the walk is cell at `pos` with
// pos = q, or len - 1 - q when `rev`. Returns whether this thread lowered a distance.
fn scan_line(lid: u32, info: vec4<u32>, rev: bool) -> bool {
    let len = info.z;
    let kind = info.w;
    let add = line_add;
    let m = line_meta;
    let w = m.w;
    var hit = false;
    var carry = INF;
    for (var start = 0u; start < len; start += TILE) {
        var cs: array<u32, PER>;
        var ds: array<u32, PER>;
        var f = vec2<u32>(0u, INF);
        for (var k = 0u; k < PER; k++) {
            let q = start + lid * PER + k;
            cs[k] = 0u;
            ds[k] = INF;
            if (q < len) {
                let pos = select(q, len - 1u - q, rev);
                let i = line_cell(info, pos);
                ds[k] = dist[i];
                cs[k] = line_step_cost(kind, i, q, rev, w, add);
            }
            f = then(f, vec2<u32>(cs[k], ds[k]));
        }
        scan_a[lid] = f;
        workgroupBarrier();
        // Unrolled ping-pong inclusive scan over LT = 32 lanes (6 barriers per tile total).
        if (lid >= 1u) {
            scan_b[lid] = then(scan_a[lid - 1u], scan_a[lid]);
        } else {
            scan_b[lid] = scan_a[lid];
        }
        workgroupBarrier();
        if (lid >= 2u) {
            scan_a[lid] = then(scan_b[lid - 2u], scan_b[lid]);
        } else {
            scan_a[lid] = scan_b[lid];
        }
        workgroupBarrier();
        if (lid >= 4u) {
            scan_b[lid] = then(scan_a[lid - 4u], scan_a[lid]);
        } else {
            scan_b[lid] = scan_a[lid];
        }
        workgroupBarrier();
        if (lid >= 8u) {
            scan_a[lid] = then(scan_b[lid - 8u], scan_b[lid]);
        } else {
            scan_a[lid] = scan_b[lid];
        }
        workgroupBarrier();
        if (lid >= 16u) {
            scan_b[lid] = then(scan_a[lid - 16u], scan_a[lid]);
        } else {
            scan_b[lid] = scan_a[lid];
        }
        workgroupBarrier();
        var before = vec2<u32>(0u, INF);
        if (lid > 0u) {
            before = scan_b[lid - 1u];
        }
        let total = scan_b[LT - 1u];
        var v = apply(before, carry);
        for (var k = 0u; k < PER; k++) {
            let q = start + lid * PER + k;
            if (q < len) {
                v = min(sadd(v, cs[k]), ds[k]);
                if (v < ds[k]) {
                    let pos = select(q, len - 1u - q, rev);
                    let cell = line_cell(info, pos);
                    if (accept_line_cell(m, kind, pos, cell, v)) {
                        hit = true;
                    }
                }
            }
        }
        carry = apply(total, carry);
    }
    return hit;
}

// Forward then backward relaxation of one line; thread 0 has put it in `line`.
fn relax_line(lid: u32) {
    if (workgroupUniformLoad(&line_go) == 0u) {
        return;
    }
    let info = workgroupUniformLoad(&line);
    if (info.z <= SERIAL_MAX) {
        if (lid == 0u) {
            var hit = walk_line_serial(info, false);
            hit = walk_line_serial(info, true) || hit;
            if (hit) {
                atomicStore(&state[0u], 1u);
            }
        }
        return;
    }
    var hit = scan_line(lid, info, false);
    storageBarrier();
    workgroupBarrier();
    hit = scan_line(lid, info, true) || hit;
    if (hit) {
        atomicStore(&line_hit, 1u);
    }
    workgroupBarrier();
    if (lid == 0u && atomicLoad(&line_hit) != 0u) {
        atomicStore(&state[0u], 1u);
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
        if (atomicLoad(&state[1u]) == 0u || atomicLoad(&dirty[row_flag(t)]) == 0u) {
            line_go = 0u;
        } else {
            atomicStore(&dirty[row_flag(t)], 0u);
            let prob = problem_of(t, 0u);
            let m = metas[prob];
            let r = t - m.rows_start;
            let l = r / m.h;
            let y = r % m.h;
            line_meta = m;
            line_add = extras[m.extra_start + l].x;
            var lo = 0u;
            var hi = m.w - 1u;
            var ok = m.w > 0u;
            var best = INF;
            if (m.n_boxes != 0u) {
                best = atomicLoad(&state[2u + prob]);
                load_layer_bound(m, l);
                if (best != INF && m.unit != 0u) {
                    lo = m.w;
                    hi = 0u;
                    ok = false;
                    let nw = line_ways_n;
                    for (var k = 0u; k < m.n_boxes; k++) {
                        let bx = line_boxes[k];
                        let dy = (max(bx.z, y) - y) + (y - min(bx.w, y));
                        line_fixed_d[k] = dy;
                        var dy_more = INF;
                        for (var w = 0u; w < nw; w++) {
                            dy_more = min(dy_more, dy * line_way_eh_ev(w).y + line_way_via(w, k));
                        }
                        if (dy * m.unit + dy_more <= best) {
                            let max_dx = max_ortho_span(m.unit, m.diag_unit, dy, best - dy_more);
                            let klo = select(0u, bx.x - max_dx, bx.x > max_dx);
                            let khi = min(m.w - 1u, bx.y + min(max_dx, m.w));
                            lo = min(lo, klo);
                            hi = max(hi, khi);
                            ok = true;
                        }
                    }
                } else {
                    for (var k = 0u; k < m.n_boxes; k++) {
                        let bx = line_boxes[k];
                        line_fixed_d[k] = (max(bx.z, y) - y) + (y - min(bx.w, y));
                    }
                }
            }
            if (ok) {
                line = vec4<u32>(m.off + l * m.w * m.h + y * m.w + lo, 1u, hi - lo + 1u, 0u);
                line_fix = vec4<u32>(l, y, lo, prob);
                line_best = best;
                line_go = 1u;
                atomicStore(&line_hit, 0u);
            } else {
                line_go = 0u;
            }
        }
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
        if (atomicLoad(&state[1u]) == 0u || atomicLoad(&dirty[col_flag(t)]) == 0u) {
            line_go = 0u;
        } else {
            atomicStore(&dirty[col_flag(t)], 0u);
            let prob = problem_of(t, 1u);
            let m = metas[prob];
            let r = t - m.cols_start;
            let l = r / m.w;
            let x = r % m.w;
            line_meta = m;
            line_add = extras[m.extra_start + l].y;
            var lo = 0u;
            var hi = m.h - 1u;
            var ok = m.h > 0u;
            var best = INF;
            if (m.n_boxes != 0u) {
                best = atomicLoad(&state[2u + prob]);
                load_layer_bound(m, l);
                if (best != INF && m.unit != 0u) {
                    lo = m.h;
                    hi = 0u;
                    ok = false;
                    let nw = line_ways_n;
                    for (var k = 0u; k < m.n_boxes; k++) {
                        let bx = line_boxes[k];
                        let dx = (max(bx.x, x) - x) + (x - min(bx.y, x));
                        line_fixed_d[k] = dx;
                        var dx_more = INF;
                        for (var w = 0u; w < nw; w++) {
                            dx_more = min(dx_more, dx * line_way_eh_ev(w).x + line_way_via(w, k));
                        }
                        if (dx * m.unit + dx_more <= best) {
                            let max_dy = max_ortho_span(m.unit, m.diag_unit, dx, best - dx_more);
                            let klo = select(0u, bx.z - max_dy, bx.z > max_dy);
                            let khi = min(m.h - 1u, bx.w + min(max_dy, m.h));
                            lo = min(lo, klo);
                            hi = max(hi, khi);
                            ok = true;
                        }
                    }
                } else {
                    for (var k = 0u; k < m.n_boxes; k++) {
                        let bx = line_boxes[k];
                        line_fixed_d[k] = (max(bx.x, x) - x) + (x - min(bx.y, x));
                    }
                }
            }
            if (ok) {
                line = vec4<u32>(m.off + l * m.w * m.h + lo * m.w + x, m.w, hi - lo + 1u, 1u);
                line_fix = vec4<u32>(l, x, lo, prob);
                line_best = best;
                line_go = 1u;
                atomicStore(&line_hit, 0u);
            } else {
                line_go = 0u;
            }
        }
    }
    relax_line(lid);
}

// Main diagonals (+1, +1) per layer: d = x + (h - 1 - y) in 0..(w + h - 1).
@compute @workgroup_size(LT)
fn relax_diag1(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let t = wid.y * p.stride_diags + wid.x;
    if (t >= p.total_diags) {
        return;
    }
    if (lid == 0u) {
        if (atomicLoad(&state[1u]) == 0u || atomicLoad(&dirty[diag1_flag(t)]) == 0u) {
            line_go = 0u;
        } else {
            atomicStore(&dirty[diag1_flag(t)], 0u);
            let prob = problem_of(t, 3u);
            let m = metas[prob];
            let n_diag = m.w + m.h - 1u;
            let r = t - m.diags_start;
            let l = r / n_diag;
            let d = r % n_diag;
            var x0: u32;
            var y0: u32;
            var len: u32;
            if (d < m.h) {
                x0 = 0u;
                y0 = m.h - 1u - d;
                len = min(m.w, d + 1u);
            } else {
                x0 = d - (m.h - 1u);
                y0 = 0u;
                len = min(m.w - x0, m.h);
            }
            var best = INF;
            if (m.n_boxes != 0u) {
                best = atomicLoad(&state[2u + prob]);
                load_layer_bound(m, l);
            }
            line = vec4<u32>(m.off + l * m.w * m.h + y0 * m.w + x0, m.w + 1u, len, 3u);
            line_meta = m;
            line_fix = vec4<u32>(l, x0, y0, prob);
            line_add = extras[m.extra_start + l].z;
            line_best = best;
            line_go = 1u;
            atomicStore(&line_hit, 0u);
        }
    }
    relax_line(lid);
}

// Anti-diagonals (+1, -1) per layer: d = x + y in 0..(w + h - 1).
@compute @workgroup_size(LT)
fn relax_diag2(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let t = wid.y * p.stride_diags + wid.x;
    if (t >= p.total_diags) {
        return;
    }
    if (lid == 0u) {
        if (atomicLoad(&state[1u]) == 0u || atomicLoad(&dirty[diag2_flag(t)]) == 0u) {
            line_go = 0u;
        } else {
            atomicStore(&dirty[diag2_flag(t)], 0u);
            let prob = problem_of(t, 4u);
            let m = metas[prob];
            let n_diag = m.w + m.h - 1u;
            let r = t - m.diags_start;
            let l = r / n_diag;
            let d = r % n_diag;
            var x0: u32;
            var y0: u32;
            var len: u32;
            if (d < m.h) {
                x0 = 0u;
                y0 = d;
                len = min(m.w, d + 1u);
            } else {
                x0 = d - (m.h - 1u);
                y0 = m.h - 1u;
                len = min(m.w - x0, m.h);
            }
            var best = INF;
            if (m.n_boxes != 0u) {
                best = atomicLoad(&state[2u + prob]);
                load_layer_bound(m, l);
            }
            line = vec4<u32>(m.off + l * m.w * m.h, 0u, len, 4u);
            line_meta = m;
            line_fix = vec4<u32>(l, x0, y0, prob);
            line_add = extras[m.extra_start + l].z;
            line_best = best;
            line_go = 1u;
            atomicStore(&line_hit, 0u);
        }
    }
    relax_line(lid);
}

@compute @workgroup_size(WG)
fn relax_vias(@builtin(global_invocation_id) gid: vec3<u32>) {
    let t = gid.y * p.stride_xys + gid.x;
    if (t >= p.total_xys || atomicLoad(&state[1u]) == 0u) {
        return;
    }
    if (atomicLoad(&dirty[xy_flag(t)]) == 0u) {
        return;
    }
    var mask = atomicExchange(&dirty[xy_flag(t)], 0u);
    if (mask == 0u) {
        return;
    }
    let prob = problem_of(t, 2u);
    let m = metas[prob];
    let best = select(INF, atomicLoad(&state[2u + prob]), m.n_boxes != 0u);
    let base_xy = (t - m.xys_start) << 5u;
    let plane = m.w * m.h;
    while (mask != 0u) {
        let bit = countTrailingZeros(mask);
        mask &= mask - 1u;
        let r = base_xy + bit;
        if (r < plane) {
            sweep_stack(m, prob, best, m.off + r, r / m.w, r % m.w);
        }
    }
}

// Before the first round: every distance INF and per-problem `best` bounds INF.
@compute @workgroup_size(WG)
fn init(@builtin(global_invocation_id) gid: vec3<u32>) {
    let t = gid.y * p.stride_cells + gid.x;
    if (t < p.total_cells) {
        if (p.contiguous_init != 0u) {
            dist[t] = INF;
        } else {
            let prob = problem_of(t, 5u);
            let m = metas[prob];
            dist[m.off + (t - m.cell_start)] = INF;
        }
    }
    if (t < p.n_problems) {
        atomicStore(&state[2u + t], metas[t].cap);
        atomicStore(&state[2u + p.n_problems + t], INF);
    }
}

// Sources at 0, their lines dirty, and `best_next` lowered if a source is already a target.
@compute @workgroup_size(WG)
fn seed(@builtin(global_invocation_id) gid: vec3<u32>) {
    let t = gid.y * p.stride_sources + gid.x;
    if (t < p.n_sources) {
        let s = sources[t];
        if (cost[s.x] == INF) {
            return;
        }
        let prob = s.y;
        let m = metas[prob];
        let local_i = s.z;
        let plane = m.w * m.h;
        let l = local_i / plane;
        let r = local_i % plane;
        let y = r / m.w;
        let x = r % m.w;
        dist[s.x] = 0u;
        if (s.w != 0u) {
            atomicMin(&state[2u + p.n_problems + prob], 0u);
        }
        mark(m, 99u, l, y, x);
    }
}

// Promote `best_next[prob]` to `best_cur[prob]` between passes.
@compute @workgroup_size(WG)
fn sync_best(@builtin(local_invocation_index) lid: u32) {
    if (atomicLoad(&state[1u]) == 0u) {
        return;
    }
    for (var i = lid; i < p.n_problems; i += WG) {
        atomicStore(&state[2u + i], min(atomicLoad(&state[2u + p.n_problems + i]), metas[i].cap));
    }
}

// Start of a multi-round submit block: reset `round_changed` and mark `active = 1`.
@compute @workgroup_size(1)
fn start_block() {
    atomicStore(&state[0u], 0u);
    atomicStore(&state[1u], 1u);
}

// Between two rounds inside one submit: what `sync_best` does, and if the round lowered no
// cell, freeze `active = 0`, so that the remaining rounds do nothing and `state[0]` stays 0
// for `pick_and_trace`.
@compute @workgroup_size(WG)
fn end_round(@builtin(local_invocation_index) lid: u32) {
    if (atomicLoad(&state[1u]) == 0u) {
        return;
    }
    for (var i = lid; i < p.n_problems; i += WG) {
        atomicStore(&state[2u + i], min(atomicLoad(&state[2u + p.n_problems + i]), metas[i].cap));
    }
    workgroupBarrier();
    if (lid == 0u) {
        let c = atomicExchange(&state[0u], 0u);
        if (c == 0u) {
            atomicStore(&state[1u], 0u);
        }
    }
}
