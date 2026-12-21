//! Cut measures of a node set `S` against `T` (the complement of `S` by default): cut size,
//! volume, normalized cut, conductance, edge, node, boundary and mixing expansion, and edge
//! and node boundaries, with NetworkX's definitions. Weights count when `weighted`, else every
//! edge counts 1.

use std::sync::Arc;

use super::frozen::Frozen;
use super::{Edge, to_ids};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

struct Sides {
    s: Vec<bool>,
    t: Vec<bool>,
    size_s: usize,
    size_t: usize,
}

fn sides(g: &Frozen, s: &[&str], t: Option<&[&str]>) -> Result<Sides> {
    let n = g.n();
    let mut in_s = vec![false; n];
    for v in g.indexes(s)? {
        in_s[v] = true;
    }
    let in_t = match t {
        Some(t) => {
            let mut in_t = vec![false; n];
            for v in g.indexes(t)? {
                in_t[v] = true;
            }
            in_t
        }
        None => in_s.iter().map(|&x| !x).collect(),
    };
    let size_s = in_s.iter().filter(|&&x| x).count();
    let size_t = in_t.iter().filter(|&&x| x).count();
    Ok(Sides {
        s: in_s,
        t: in_t,
        size_s,
        size_t,
    })
}

fn w(weighted: bool, x: u64) -> u128 {
    if weighted { u128::from(x) } else { 1 }
}

/// Total weight of the edges from `s` to `t` (plus `t` to `s` if directed).
fn cut(g: &Frozen, sd: &Sides, weighted: bool) -> u128 {
    let mut total = 0;
    for (u, v, x) in g.edge_list() {
        let forward = sd.s[u] && sd.t[v];
        let backward = sd.t[u] && sd.s[v];
        if forward || backward {
            total += w(weighted, x);
        }
    }
    total
}

/// Weighted size of the cut between `s` and `t` (default: the rest of the graph).
pub fn cut_size(
    snapshot: &Snapshot,
    s: &[&str],
    t: Option<&[&str]>,
    weighted: bool,
) -> Result<u128> {
    let g = snapshot.frozen();
    let sd = sides(&g, s, t)?;
    Ok(cut(&g, &sd, weighted))
}

fn volume_of(g: &Frozen, set: &[bool], weighted: bool) -> u128 {
    (0..g.n())
        .filter(|&v| set[v])
        .map(|v| {
            let base: u128 = g.out_w(v).iter().map(|&x| w(weighted, x)).sum();
            // An undirected self-loop counts twice in the degree.
            match (g.directed, g.weight(v, v)) {
                (false, Some(x)) => base + w(weighted, x),
                _ => base,
            }
        })
        .sum()
}

/// Volume of `s`: the sum of its (out-)degrees, weighted when `weighted`.
pub fn volume(snapshot: &Snapshot, s: &[&str], weighted: bool) -> Result<u128> {
    let g = snapshot.frozen();
    let sd = sides(&g, s, None)?;
    Ok(volume_of(&g, &sd.s, weighted))
}

fn ratio(num: u128, den: u128, what: &str) -> Result<f64> {
    if den == 0 {
        Err(Error::InvalidArgument(format!(
            "{what} is undefined: zero denominator"
        )))
    } else {
        Ok(num as f64 / den as f64)
    }
}

/// Normalized cut size: `cut * (1 / vol(S) + 1 / vol(T))`.
pub fn normalized_cut_size(
    snapshot: &Snapshot,
    s: &[&str],
    t: Option<&[&str]>,
    weighted: bool,
) -> Result<f64> {
    let g = snapshot.frozen();
    let sd = sides(&g, s, t)?;
    let c = cut(&g, &sd, weighted);
    let (vs, vt) = (
        volume_of(&g, &sd.s, weighted),
        volume_of(&g, &sd.t, weighted),
    );
    Ok(c as f64 * (1.0 / vs as f64 + 1.0 / vt as f64))
}

/// Conductance: `cut / min(vol(S), vol(T))`.
pub fn conductance(
    snapshot: &Snapshot,
    s: &[&str],
    t: Option<&[&str]>,
    weighted: bool,
) -> Result<f64> {
    let g = snapshot.frozen();
    let sd = sides(&g, s, t)?;
    let c = cut(&g, &sd, weighted);
    let m = volume_of(&g, &sd.s, weighted).min(volume_of(&g, &sd.t, weighted));
    ratio(c, m, "the conductance")
}

/// Edge expansion: `cut / min(|S|, |T|)`.
pub fn edge_expansion(
    snapshot: &Snapshot,
    s: &[&str],
    t: Option<&[&str]>,
    weighted: bool,
) -> Result<f64> {
    let g = snapshot.frozen();
    let sd = sides(&g, s, t)?;
    let c = cut(&g, &sd, weighted);
    ratio(c, sd.size_s.min(sd.size_t) as u128, "the edge expansion")
}

/// Mixing expansion: `cut / (2 m)` for `m` edges.
pub fn mixing_expansion(
    snapshot: &Snapshot,
    s: &[&str],
    t: Option<&[&str]>,
    weighted: bool,
) -> Result<f64> {
    let g = snapshot.frozen();
    let sd = sides(&g, s, t)?;
    let c = cut(&g, &sd, weighted);
    ratio(c, 2 * g.edges as u128, "the mixing expansion")
}

/// Node expansion: the number of nodes adjacent from `s` (out-neighbors if directed, including
/// members of `s`) divided by `|S|`.
pub fn node_expansion(snapshot: &Snapshot, s: &[&str]) -> Result<f64> {
    let g = snapshot.frozen();
    let sd = sides(&g, s, None)?;
    let mut hit = vec![false; g.n()];
    for v in (0..g.n()).filter(|&v| sd.s[v]) {
        for &u in g.out(v) {
            hit[u as usize] = true;
        }
    }
    ratio(
        hit.iter().filter(|&&x| x).count() as u128,
        sd.size_s as u128,
        "the node expansion",
    )
}

/// Boundary expansion: `|node_boundary(S)| / |S|`.
pub fn boundary_expansion(snapshot: &Snapshot, s: &[&str]) -> Result<f64> {
    let boundary = node_boundary(snapshot, s, None)?.len();
    let g = snapshot.frozen();
    let sd = sides(&g, s, None)?;
    ratio(
        boundary as u128,
        sd.size_s as u128,
        "the boundary expansion",
    )
}

/// Edges with one end in `s` and the other in `t` (default: outside `s`), as `(u, v)` with `u`
/// in `s` (out-edges of `s` if directed), sorted.
pub fn edge_boundary(snapshot: &Snapshot, s: &[&str], t: Option<&[&str]>) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    let sd = sides(&g, s, t)?;
    let mut out = Vec::new();
    for u in (0..g.n()).filter(|&v| sd.s[v]) {
        for &v in g.out(u) {
            let v = v as usize;
            if sd.t[v] && !(t.is_none() && sd.s[v]) {
                out.push((g.id(u), g.id(v)));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Nodes outside `s` adjacent from it (out-neighbors if directed), restricted to `t` if given;
/// sorted.
pub fn node_boundary(snapshot: &Snapshot, s: &[&str], t: Option<&[&str]>) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    let sd = sides(&g, s, t)?;
    let mut hit = vec![false; g.n()];
    for u in (0..g.n()).filter(|&v| sd.s[v]) {
        for &v in g.out(u) {
            let v = v as usize;
            if !sd.s[v] && sd.t[v] {
                hit[v] = true;
            }
        }
    }
    Ok(to_ids(&g, (0..g.n()).filter(|&v| hit[v])))
}
