// PageRank as defined by LDBC Graphalytics (the core `pagerank`), in f32, by pulling over the
// incoming arcs. One iteration runs four passes:
//   contributions: contrib[u] = rank[u] / out(u), dangling ranks summed per workgroup;
//   reduce_dangling: the dangling total into partial[groups];
//   ranks: next[v] = (1 - d)/n + d * dangling/n + d * sum of contrib over the sources of v,
//          and |next[v] - rank[v]| summed per workgroup;
//   reduce_change: the L1 change into partial[groups + 1].
// The incoming sum is accumulated in 64-bit fixed point (two u32 words, 60 fractional bits):
// integer addition is exact and associative on every backend, so the sum is independent of the
// in-degree and of the summation order, where a sequential f32 sum loses about n * 2^-24 of its
// value at a vertex with n incoming arcs.

struct Params {
    n: u32,
    groups: u32,
    damping: f32,
    teleport: f32,
}

@group(0) @binding(0) var<storage, read> offsets: array<u32>;
@group(0) @binding(1) var<storage, read> sources: array<u32>;
@group(0) @binding(2) var<storage, read> out_degree: array<u32>;
@group(0) @binding(3) var<storage, read_write> rank: array<f32>;
@group(0) @binding(4) var<storage, read_write> next: array<f32>;
@group(0) @binding(5) var<storage, read_write> contrib: array<f32>;
@group(0) @binding(6) var<storage, read_write> partial: array<f32>;
@group(0) @binding(7) var<uniform> params: Params;

var<workgroup> scratch: array<f32, 256>;

fn vertex(wid: vec3<u32>, groups: vec3<u32>, lid: u32) -> u32 {
    return (wid.y * groups.x + wid.x) * 256u + lid;
}

// Sums `scratch` over the workgroup; every invocation must call it (uniform control flow).
fn workgroup_sum(lid: u32, value: f32) -> f32 {
    scratch[lid] = value;
    workgroupBarrier();
    for (var stride = 128u; stride > 0u; stride = stride / 2u) {
        if (lid < stride) {
            scratch[lid] = scratch[lid] + scratch[lid + stride];
        }
        workgroupBarrier();
    }
    return scratch[0];
}

@compute @workgroup_size(256)
fn contributions(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) groups: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let v = vertex(wid, groups, lid);
    var dangling = 0.0;
    if (v < params.n) {
        let degree = out_degree[v];
        if (degree > 0u) {
            contrib[v] = rank[v] / f32(degree);
        } else {
            contrib[v] = 0.0;
            dangling = rank[v];
        }
    }
    let total = workgroup_sum(lid, dangling);
    // A two-dimensional grid can have spare workgroups past `params.groups`.
    let group = wid.y * groups.x + wid.x;
    if (lid == 0u && group < params.groups) {
        partial[group] = total;
    }
}

fn reduce_into(lid: u32, slot: u32) {
    var sum = 0.0;
    for (var i = lid; i < params.groups; i = i + 256u) {
        sum = sum + partial[i];
    }
    let total = workgroup_sum(lid, sum);
    if (lid == 0u) {
        partial[slot] = total;
    }
}

@compute @workgroup_size(256)
fn reduce_dangling(@builtin(local_invocation_index) lid: u32) {
    reduce_into(lid, params.groups);
}

// round(c * 2^60) as a 64-bit integer (x: low word, y: high word), for 0 <= c < 8. A
// contribution is at most the total rank mass (1), so the sum of a vertex's contributions stays
// below 8 and fits as well. Zero, subnormals and terms below 2^-61 round to 0.
fn fixed(c: f32) -> vec2<u32> {
    let bits = bitcast<u32>(c);
    let exponent = i32((bits >> 23u) & 0xffu);
    if (exponent == 0) {
        return vec2<u32>(0u, 0u);
    }
    // c = m * 2^(exponent - 150) with a 24-bit m, so c * 2^60 = m * 2^(exponent - 90).
    let m = (bits & 0x7fffffu) | 0x800000u;
    let shift = exponent - 90;
    if (shift < 0) {
        let k = u32(-shift);
        if (k > 24u) {
            return vec2<u32>(0u, 0u);
        }
        return vec2<u32>((m + (1u << (k - 1u))) >> k, 0u);
    }
    let k = u32(shift);
    if (k == 0u) {
        return vec2<u32>(m, 0u);
    }
    if (k < 32u) {
        return vec2<u32>(m << k, m >> (32u - k));
    }
    return vec2<u32>(0u, m << (k - 32u));
}

@compute @workgroup_size(256)
fn ranks(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) groups: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let v = vertex(wid, groups, lid);
    var change = 0.0;
    if (v < params.n) {
        var low = 0u;
        var high = 0u;
        let end = offsets[v + 1u];
        for (var e = offsets[v]; e < end; e = e + 1u) {
            let term = fixed(contrib[sources[e]]);
            let sum = low + term.x;
            high = high + term.y + select(0u, 1u, sum < low);
            low = sum;
        }
        let incoming = ldexp(f32(high), -28) + ldexp(f32(low), -60);
        let base = params.teleport + params.damping * partial[params.groups] / f32(params.n);
        let value = base + params.damping * incoming;
        change = abs(value - rank[v]);
        next[v] = value;
    }
    let total = workgroup_sum(lid, change);
    let group = wid.y * groups.x + wid.x;
    if (lid == 0u && group < params.groups) {
        partial[group] = total;
    }
}

@compute @workgroup_size(256)
fn reduce_change(@builtin(local_invocation_index) lid: u32) {
    reduce_into(lid, params.groups + 1u);
}
