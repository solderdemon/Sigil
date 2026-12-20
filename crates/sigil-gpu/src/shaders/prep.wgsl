// Materialise per-problem window `(cost, via_penalty)` arrays directly on the GPU from
// one shared base `RoutingGrid` plus sparse `CellDelta` overrides.
// Uses 7 storage buffers (<= 8 WebGPU default limit).

const INF: u32 = 0xffffffffu;
const NO_OWNER: u32 = 0xffffffffu;
const WG: u32 = 64u;

struct PrepParams {
    nx: u32,
    ny: u32,
    nl: u32,
    n_mat: u32,
    total_mat_cells: u32,
    stride_mat: u32,
    total_deltas: u32,
    stride_deltas: u32,
}

struct MatMeta {
    prob_off: u32,
    mat_cell_start: u32,
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    net: u32,
    _pad: u32,
}

@group(0) @binding(0) var<uniform> gp: PrepParams;
@group(0) @binding(1) var<storage, read> mat_metas: array<MatMeta>;
@group(0) @binding(2) var<storage, read> base_cost: array<u32>;
@group(0) @binding(3) var<storage, read> base_owner: array<u32>;
@group(0) @binding(4) var<storage, read> base_vp: array<u32>;
@group(0) @binding(5) var<storage, read> deltas: array<vec4<u32>>;
@group(0) @binding(6) var<storage, read_write> prob_cost: array<u32>;
@group(0) @binding(7) var<storage, read_write> prob_vp: array<u32>;

@compute @workgroup_size(WG)
fn materialize_windows(@builtin(global_invocation_id) gid: vec3<u32>) {
    let t = gid.y * gp.stride_mat + gid.x;
    if (t >= gp.total_mat_cells) {
        return;
    }
    var lo = 0u;
    var hi = gp.n_mat;
    while (hi - lo > 1u) {
        let mid = (lo + hi) / 2u;
        if (mat_metas[mid].mat_cell_start <= t) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let m = mat_metas[lo];
    let local_i = t - m.mat_cell_start;
    let plane = m.w * m.h;
    let l = local_i / plane;
    let r = local_i % plane;
    let ly = r / m.w;
    let lx = r % m.w;
    let gc = (l * gp.ny + (m.y0 + ly)) * gp.nx + (m.x0 + lx);
    let c = base_cost[gc];
    let o = base_owner[gc];
    let dst = m.prob_off + local_i;
    prob_cost[dst] = select(INF, c, c != INF && (o == NO_OWNER || o == m.net));
    prob_vp[dst] = base_vp[gc];
}

@compute @workgroup_size(WG)
fn apply_deltas(@builtin(global_invocation_id) gid: vec3<u32>) {
    let t = gid.y * gp.stride_deltas + gid.x;
    if (t < gp.total_deltas) {
        let d = deltas[t];
        prob_cost[d.x] = d.y;
        prob_vp[d.x] = d.z;
    }
}
