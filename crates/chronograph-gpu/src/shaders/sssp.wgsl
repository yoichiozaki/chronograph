// Single-source shortest paths by frontier Bellman–Ford: a vertex active in round r relaxes its
// arcs; a vertex whose distance improves joins the frontier of round r + 1. Distances only decrease
// (atomicMin), so the fixed point is the exact shortest-path distances. The host guarantees that
// no sum `distance + weight` can overflow 32 bits.

struct Params {
    n: u32,
    round: u32,
    pad0: u32,
    pad1: u32,
}

@group(0) @binding(0) var<storage, read> offsets: array<u32>;
@group(0) @binding(1) var<storage, read> targets: array<u32>;
@group(0) @binding(2) var<storage, read> weights: array<u32>;
@group(0) @binding(3) var<storage, read_write> dist: array<atomic<u32>>;
@group(0) @binding(4) var<storage, read_write> frontier: array<atomic<u32>>;
@group(0) @binding(5) var<storage, read_write> changed: array<atomic<u32>>;
@group(0) @binding(6) var<uniform> params: Params;

@compute @workgroup_size(256)
fn main(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) groups: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let v = (wid.y * groups.x + wid.x) * 256u + lid;
    if (v >= params.n) {
        return;
    }
    if (atomicLoad(&frontier[v]) != params.round) {
        return;
    }
    let dv = atomicLoad(&dist[v]);
    let end = offsets[v + 1u];
    for (var e = offsets[v]; e < end; e = e + 1u) {
        let w = targets[e];
        let candidate = dv + weights[e];
        if (candidate < atomicLoad(&dist[w])) {
            let previous = atomicMin(&dist[w], candidate);
            if (candidate < previous) {
                atomicStore(&frontier[w], params.round + 1u);
                atomicMax(&changed[0], 1u);
            }
        }
    }
}
