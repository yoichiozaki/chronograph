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

/// Total weight of the edges between `s` and `t`: an undirected edge once if one end is in
/// `s` and the other in `t`; an arc once for each of the boundaries from `s` to `t` and from
/// `t` to `s` it belongs to (both, if both ends are in both sets), as NetworkX.
fn cut(g: &Frozen, sd: &Sides, weighted: bool) -> u128 {
    let mut total = 0;
    for (u, v, x) in g.edge_list() {
        let forward = sd.s[u] && sd.t[v];
        let backward = sd.t[u] && sd.s[v];
        let times = if g.directed {
            u128::from(forward) + u128::from(backward)
        } else {
            u128::from(forward || backward)
        };
        total += times * w(weighted, x);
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

/// Normalized cut size: `cut * (1 / vol(S) + 1 / vol(T))`; `InvalidArgument` if either volume
/// is zero, where it is undefined (NetworkX divides by zero).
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
    let what = "the normalized cut size";
    Ok(c as f64 * (ratio(1, vs, what)? + ratio(1, vt, what)?))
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
/// in `s` (out-edges of `s` if directed), sorted. An undirected edge appears once, as
/// `(u, v)` with `u <= v` if both orientations qualify.
pub fn edge_boundary(snapshot: &Snapshot, s: &[&str], t: Option<&[&str]>) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    let sd = sides(&g, s, t)?;
    let mut out = Vec::new();
    for u in (0..g.n()).filter(|&v| sd.s[v]) {
        for &v in g.out(u) {
            let v = v as usize;
            if sd.t[v]
                && !(t.is_none() && sd.s[v])
                && (g.directed || v >= u || !(sd.s[v] && sd.t[u]))
            {
                out.push((g.id(u), g.id(v)));
            }
        }
    }
    crate::cancel::sort(&mut out);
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::super::rng::Rng;
    use super::*;
    use crate::graph::Graph;

    fn snapshot(directed: bool, nodes: &[&str], edges: &[(&str, &str, u64)]) -> Snapshot {
        let mut names: BTreeSet<&str> = nodes.iter().copied().collect();
        for &(u, v, _) in edges {
            names.extend([u, v]);
        }
        let mut g = Graph::new(directed);
        g.add_nodes(names).unwrap();
        g.add_edges(edges.iter().copied()).unwrap();
        g.commit("test")
    }

    fn pairs(edges: &[Edge]) -> Vec<(&str, &str)> {
        edges.iter().map(|(u, v)| (&**u, &**v)).collect()
    }

    #[test]
    fn normalized_cut_size_rejects_zero_volumes() {
        let undefined = |r: Result<f64>| assert!(matches!(r, Err(Error::InvalidArgument(_))));
        // The head of a directed edge has no out-volume.
        let s = snapshot(true, &[], &[("a", "b", 1)]);
        undefined(normalized_cut_size(&s, &["a"], None, false));
        undefined(normalized_cut_size(&s, &["a"], Some(&["b"]), true));
        // An empty side, an isolated node, and volumes of weight zero.
        let s = snapshot(false, &["c"], &[("a", "b", 2)]);
        undefined(normalized_cut_size(&s, &[], None, false));
        undefined(normalized_cut_size(&s, &["a"], Some(&["c"]), false));
        let zero = snapshot(false, &[], &[("a", "b", 0)]);
        undefined(normalized_cut_size(&zero, &["a"], None, true));
        // Positive volumes as before: cut 2, volumes 2 and 2.
        assert_eq!(
            normalized_cut_size(&s, &["a"], Some(&["b"]), true).unwrap(),
            2.0
        );
        assert_eq!(
            normalized_cut_size(&zero, &["a"], None, false).unwrap(),
            2.0
        );
    }

    #[test]
    fn overlapping_sets_count_edges_as_networkx() {
        let both = ["a", "b"];
        let s = snapshot(false, &[], &[("a", "b", 3)]);
        assert_eq!(
            pairs(&edge_boundary(&s, &both, Some(&both)).unwrap()),
            [("a", "b")]
        );
        assert_eq!(cut_size(&s, &both, Some(&both), true).unwrap(), 3);
        let s = snapshot(true, &[], &[("a", "b", 3)]);
        assert_eq!(
            pairs(&edge_boundary(&s, &both, Some(&both)).unwrap()),
            [("a", "b")]
        );
        assert_eq!(cut_size(&s, &both, Some(&both), true).unwrap(), 6);
        // Random graphs and sets against NetworkX's definitions.
        let mut rng = Rng::new(77);
        for round in 0..300 {
            let directed = round % 2 == 0;
            let n = 1 + rng.below(6) as usize;
            let names: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            let mut edges = Vec::new();
            for u in 0..n {
                for v in if directed { 0 } else { u }..n {
                    if rng.below(3) == 0 {
                        edges.push((refs[u], refs[v], 1 + rng.below(4)));
                    }
                }
            }
            let g = snapshot(directed, &refs, &edges);
            let pick = |rng: &mut Rng| -> Vec<&str> {
                refs.iter().copied().filter(|_| rng.below(2) == 0).collect()
            };
            let (set_s, set_t) = (pick(&mut rng), pick(&mut rng));
            let (ins, int) = (|x: &str| set_s.contains(&x), |x: &str| set_t.contains(&x));
            let mut want_edges = Vec::new();
            let mut want_cut = 0u128;
            for &(u, v, w) in &edges {
                let (forward, backward) = (ins(u) && int(v), ins(v) && int(u));
                if directed {
                    if forward {
                        want_edges.push((u, v));
                    }
                    want_cut += u128::from(w) * (u128::from(forward) + u128::from(backward));
                } else if forward || backward {
                    want_edges.push(if forward { (u, v) } else { (v, u) });
                    want_cut += u128::from(w);
                }
            }
            want_edges.sort_unstable();
            let got = edge_boundary(&g, &set_s, Some(&set_t)).unwrap();
            assert_eq!(pairs(&got), want_edges, "{edges:?} {set_s:?} {set_t:?}");
            assert_eq!(cut_size(&g, &set_s, Some(&set_t), true).unwrap(), want_cut);
        }
    }
}
