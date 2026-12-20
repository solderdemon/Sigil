// Pick the nearest target by `(dist, global_cell)` and backtrace its shortest path in
// VRAM once `state[0] == 0` (converged), matching `WindowProblem::backtrace` bit for bit.
// Uses 8 storage buffers (the WebGPU default limit).

const INF: u32 = 0xffffffffu;
const WG: u32 = 64u;

struct TraceParams {
    n_problems: u32,
    nx: u32,
    ny: u32,
    max_trace: u32,
    force: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

struct TraceMeta {
    off: u32,
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    nl: u32,
    via_cost: u32,
    extra_start: u32,
    diagonal: u32,
    t_start: u32,
    t_len: u32,
    _pad: u32,
}

@group(0) @binding(0) var<uniform> tp: TraceParams;
@group(0) @binding(1) var<storage, read> trace_metas: array<TraceMeta>;
@group(0) @binding(2) var<storage, read> cost: array<u32>;
@group(0) @binding(3) var<storage, read> via_penalty: array<u32>;
@group(0) @binding(4) var<storage, read> extras: array<vec4<u32>>;
@group(0) @binding(5) var<storage, read> dist: array<u32>;
@group(0) @binding(6) var<storage, read> target_list: array<u32>;
@group(0) @binding(7) var<storage, read> state: array<u32>;
@group(0) @binding(8) var<storage, read_write> trace_out: array<u32>;

fn sadd(a: u32, b: u32) -> u32 {
    return select(a + b, INF, a > INF - b);
}

fn diag_cost(c: u32) -> u32 {
    if (c == INF) {
        return INF;
    }
    return sadd(c, (c / 70u) * 29u + ((c % 70u) * 29u) / 70u);
}

fn global_of(m: TraceMeta, loc: u32) -> u32 {
    let plane = m.w * m.h;
    let l = loc / plane;
    let r = loc % plane;
    return (l * tp.ny + (m.y0 + r / m.w)) * tp.nx + (m.x0 + r % m.w);
}

var<workgroup> red_d: array<u32, WG>;
var<workgroup> red_g: array<u32, WG>;
var<workgroup> red_l: array<u32, WG>;

@compute @workgroup_size(WG)
fn pick_and_trace(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let prob = wid.x;
    if (prob >= tp.n_problems) {
        return;
    }
    let chg = state[0u];
    if (prob == 0u && lid == 0u) {
        trace_out[0u] = chg;
    }
    if (chg != 0u && tp.force == 0u) {
        return;
    }
    let m = trace_metas[prob];
    var my_d = INF;
    var my_g = INF;
    var my_l = INF;
    for (var i = lid; i < m.t_len; i += WG) {
        let loc = target_list[m.t_start + i];
        let d = dist[m.off + loc];
        if (d != INF) {
            let gc = global_of(m, loc);
            if (d < my_d || (d == my_d && gc < my_g)) {
                my_d = d;
                my_g = gc;
                my_l = loc;
            }
        }
    }
    red_d[lid] = my_d;
    red_g[lid] = my_g;
    red_l[lid] = my_l;
    workgroupBarrier();
    for (var s = 32u; s > 0u; s >>= 1u) {
        if (lid < s) {
            let od = red_d[lid + s];
            let og = red_g[lid + s];
            if (od < red_d[lid] || (od == red_d[lid] && og < red_g[lid])) {
                red_d[lid] = od;
                red_g[lid] = og;
                red_l[lid] = red_l[lid + s];
            }
        }
        workgroupBarrier();
    }

    if (lid != 0u) {
        return;
    }
    let out_base = 1u + prob * tp.max_trace;
    if (red_d[0u] == INF) {
        trace_out[out_base] = INF;
        trace_out[out_base + 1u] = 0u;
        return;
    }
    trace_out[out_base] = red_g[0u];

    let w = m.w;
    let h = m.h;
    let nl = m.nl;
    let plane = w * h;
    let diag = m.diagonal != 0u;
    let cap = tp.max_trace - 2u;

    var cur = red_l[0u];
    var last: i32 = 0;
    var count = 0u;
    loop {
        if (count >= cap) {
            trace_out[out_base + 1u] = INF;
            return;
        }
        trace_out[out_base + 2u + count] = global_of(m, cur);
        count += 1u;

        let g_cur = m.off + cur;
        let d_cur = dist[g_cur];
        if (d_cur == 0u) {
            break;
        }
        let l = cur / plane;
        let r = cur % plane;
        let x = r % w;
        let y = r / w;
        let west = x > 0u;
        let east = x + 1u < w;
        let north = y > 0u;
        let south = y + 1u < h;

        let c_val = cost[g_cur];
        let ext = extras[m.extra_start + l];
        let ch_cur = sadd(c_val, ext.x);
        let cv_cur = sadd(c_val, ext.y);
        let cd_val = sadd(diag_cost(c_val), ext.z);
        let cz_cur = sadd(sadd(c_val, m.via_cost), via_penalty[g_cur]);

        var has_chosen = false;
        var chosen_n = 0u;
        var chosen_delta: i32 = 0;

        // 0: west (x - 1)
        if (west) {
            let n = cur - 1u;
            let dn = dist[m.off + n];
            if (dn != INF && sadd(dn, ch_cur) == d_cur) {
                let dlt = i32(n) - i32(cur);
                if (!has_chosen || dlt == last) {
                    has_chosen = true; chosen_n = n; chosen_delta = dlt;
                }
            }
        }
        // 1: east (x + 1)
        if (east) {
            let n = cur + 1u;
            let dn = dist[m.off + n];
            if (dn != INF && sadd(dn, ch_cur) == d_cur) {
                let dlt = i32(n) - i32(cur);
                if (!has_chosen || dlt == last) {
                    has_chosen = true; chosen_n = n; chosen_delta = dlt;
                }
            }
        }
        // 2: north (y - 1)
        if (north) {
            let n = cur - w;
            let dn = dist[m.off + n];
            if (dn != INF && sadd(dn, cv_cur) == d_cur) {
                let dlt = i32(n) - i32(cur);
                if (!has_chosen || dlt == last) {
                    has_chosen = true; chosen_n = n; chosen_delta = dlt;
                }
            }
        }
        // 3: south (y + 1)
        if (south) {
            let n = cur + w;
            let dn = dist[m.off + n];
            if (dn != INF && sadd(dn, cv_cur) == d_cur) {
                let dlt = i32(n) - i32(cur);
                if (!has_chosen || dlt == last) {
                    has_chosen = true; chosen_n = n; chosen_delta = dlt;
                }
            }
        }
        // 4..7: diagonals (-1,-1), (+1,-1), (-1,+1), (+1,+1)
        if (diag) {
            let cw = select(INF, cost[g_cur - 1u], west);
            let ce = select(INF, cost[g_cur + 1u], east);
            let cn = select(INF, cost[g_cur - w], north);
            let cs = select(INF, cost[g_cur + w], south);
            if (west && north && cw != INF && cn != INF) {
                let n = cur - w - 1u;
                let dn = dist[m.off + n];
                if (dn != INF && sadd(dn, cd_val) == d_cur) {
                    let dlt = i32(n) - i32(cur);
                    if (!has_chosen || dlt == last) {
                        has_chosen = true; chosen_n = n; chosen_delta = dlt;
                    }
                }
            }
            if (east && north && ce != INF && cn != INF) {
                let n = cur - w + 1u;
                let dn = dist[m.off + n];
                if (dn != INF && sadd(dn, cd_val) == d_cur) {
                    let dlt = i32(n) - i32(cur);
                    if (!has_chosen || dlt == last) {
                        has_chosen = true; chosen_n = n; chosen_delta = dlt;
                    }
                }
            }
            if (west && south && cw != INF && cs != INF) {
                let n = cur + w - 1u;
                let dn = dist[m.off + n];
                if (dn != INF && sadd(dn, cd_val) == d_cur) {
                    let dlt = i32(n) - i32(cur);
                    if (!has_chosen || dlt == last) {
                        has_chosen = true; chosen_n = n; chosen_delta = dlt;
                    }
                }
            }
            if (east && south && ce != INF && cs != INF) {
                let n = cur + w + 1u;
                let dn = dist[m.off + n];
                if (dn != INF && sadd(dn, cd_val) == d_cur) {
                    let dlt = i32(n) - i32(cur);
                    if (!has_chosen || dlt == last) {
                        has_chosen = true; chosen_n = n; chosen_delta = dlt;
                    }
                }
            }
        }
        // 8: l - 1
        if (l > 0u) {
            let n = cur - plane;
            let dn = dist[m.off + n];
            if (dn != INF && sadd(dn, cz_cur) == d_cur) {
                let dlt = i32(n) - i32(cur);
                if (!has_chosen || dlt == last) {
                    has_chosen = true; chosen_n = n; chosen_delta = dlt;
                }
            }
        }
        // 9: l + 1
        if (l + 1u < nl) {
            let n = cur + plane;
            let dn = dist[m.off + n];
            if (dn != INF && sadd(dn, cz_cur) == d_cur) {
                let dlt = i32(n) - i32(cur);
                if (!has_chosen || dlt == last) {
                    has_chosen = true; chosen_n = n; chosen_delta = dlt;
                }
            }
        }

        if (!has_chosen) {
            trace_out[out_base + 1u] = INF;
            return;
        }
        last = chosen_delta;
        cur = chosen_n;
    }
    trace_out[out_base + 1u] = count;
}
