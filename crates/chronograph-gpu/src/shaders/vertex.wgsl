// The index computation of every kernel (`kernel` in lib.rs appends this file to each).

// The vertex of an invocation. Spare workgroups get an index that is not below `params.n`: from
// workgroup 2^24 on, `group * 256` would wrap to the first vertices, so these get 2^32 - 1, more
// than any graph's last vertex. The grid has at most 65,535 x 65,535 workgroups, so `group` itself
// cannot wrap.
fn vertex(wid: vec3<u32>, groups: vec3<u32>, lid: u32) -> u32 {
    let group = wid.y * groups.x + wid.x;
    return select(group * 256u + lid, 0xffffffffu, group >= 0x1000000u);
}
