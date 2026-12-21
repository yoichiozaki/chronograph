// Connected components by minimum-label propagation with pointer jumping. Labels are vertex
// indexes of the same component and only decrease, so the fixed point labels every vertex with
// the smallest index of its component. `hook` pulls the smallest neighbor label and reports any
// change; `jump` shortcuts label chains (labels[v] <- labels[labels[v]]).

struct Params {
    n: u32,
    pad0: u32,
    pad1: u32,
    pad2: u32,
}

@group(0) @binding(0) var<storage, read> offsets: array<u32>;
@group(0) @binding(1) var<storage, read> targets: array<u32>;
@group(0) @binding(2) var<storage, read_write> labels: array<atomic<u32>>;
@group(0) @binding(3) var<storage, read_write> changed: array<atomic<u32>>;
@group(0) @binding(4) var<uniform> params: Params;

fn vertex(wid: vec3<u32>, groups: vec3<u32>, lid: u32) -> u32 {
    return (wid.y * groups.x + wid.x) * 256u + lid;
}

@compute @workgroup_size(256)
fn hook(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) groups: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let v = vertex(wid, groups, lid);
    if (v >= params.n) {
        return;
    }
    let own = atomicLoad(&labels[v]);
    var best = own;
    let end = offsets[v + 1u];
    for (var e = offsets[v]; e < end; e = e + 1u) {
        best = min(best, atomicLoad(&labels[targets[e]]));
    }
    if (best < own) {
        atomicMin(&labels[v], best);
        atomicMax(&changed[0], 1u);
    }
}

@compute @workgroup_size(256)
fn jump(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) groups: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let v = vertex(wid, groups, lid);
    if (v >= params.n) {
        return;
    }
    let label = atomicLoad(&labels[v]);
    let root = atomicLoad(&labels[label]);
    if (root < label) {
        atomicMin(&labels[v], root);
    }
}
