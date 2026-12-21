// Level-synchronous breadth-first search: every vertex of the current level marks its unseen
// neighbors with the next level. Levels only decrease (atomicMin), so concurrent discoveries of
// one vertex agree.

struct Params {
    n: u32,
    level: u32,
    pad0: u32,
    pad1: u32,
}

const UNSEEN: u32 = 0xffffffffu;

@group(0) @binding(0) var<storage, read> offsets: array<u32>;
@group(0) @binding(1) var<storage, read> targets: array<u32>;
@group(0) @binding(2) var<storage, read_write> levels: array<atomic<u32>>;
@group(0) @binding(3) var<storage, read_write> changed: array<atomic<u32>>;
@group(0) @binding(4) var<uniform> params: Params;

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
    if (atomicLoad(&levels[v]) != params.level) {
        return;
    }
    let next = params.level + 1u;
    let end = offsets[v + 1u];
    for (var e = offsets[v]; e < end; e = e + 1u) {
        let w = targets[e];
        if (atomicLoad(&levels[w]) == UNSEEN) {
            atomicMin(&levels[w], next);
            atomicMax(&changed[0], 1u);
        }
    }
}
