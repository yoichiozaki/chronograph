// PageRank as defined by LDBC Graphalytics (the core `pagerank`), in f32, by pulling over the
// incoming arcs. One iteration runs four passes:
//   contributions: contrib[u] = rank[u] / out(u), dangling ranks summed per workgroup;
//   reduce_dangling: the dangling total into partial[groups];
//   ranks: next[v] = (1 - d)/n + d * dangling/n + d * sum of contrib over the sources of v,
//          and |next[v] - rank[v]| summed per workgroup;
//   reduce_change: the L1 change into partial[groups + 1].
// Sources are listed in ID order, the summation order of the CPU implementation.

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

@compute @workgroup_size(256)
fn ranks(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) groups: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let v = vertex(wid, groups, lid);
    var change = 0.0;
    if (v < params.n) {
        var sum = 0.0;
        let end = offsets[v + 1u];
        for (var e = offsets[v]; e < end; e = e + 1u) {
            sum = sum + contrib[sources[e]];
        }
        let base = params.teleport + params.damping * partial[params.groups] / f32(params.n);
        let value = base + params.damping * sum;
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
