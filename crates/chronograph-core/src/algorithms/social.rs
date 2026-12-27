//! Social network measures: the triadic census of a directed graph and Burt's structural
//! holes (constraint and effective size).

use std::sync::Arc;

use super::frozen::Frozen;
use super::{NodeMap, require_directed, to_map};
use crate::cancel::poll_by;
use crate::error::Result;
use crate::graph::Snapshot;

/// The sixteen triad types of the MAN classification (Holland and Leinhardt), in the order of
/// [`triadic_census`]'s documentation: mutual, asymmetric and null dyad counts, then a letter
/// for the variant (Down, Up, Cyclic, Transitive).
pub const TRIAD_NAMES: [&str; 16] = [
    "003", "012", "102", "021D", "021U", "021C", "111D", "111U", "030T", "030C", "201", "120D",
    "120U", "120C", "210", "300",
];

/// Batagelj and Mrvar's code of each of the 64 arc patterns of a triad, as an index into
/// [`TRIAD_NAMES`] plus one.
const TRICODES: [u8; 64] = [
    1, 2, 2, 3, 2, 4, 6, 8, 2, 6, 5, 7, 3, 8, 7, 11, 2, 6, 4, 8, 5, 9, 9, 13, 6, 10, 9, 14, 7, 14,
    12, 15, 2, 5, 6, 7, 6, 9, 10, 14, 4, 9, 9, 12, 8, 13, 14, 15, 3, 7, 8, 11, 7, 12, 14, 15, 8,
    14, 13, 15, 11, 15, 15, 16,
];

/// Neighbors in either direction, without the node itself.
fn others(g: &Frozen, v: usize) -> Vec<u32> {
    let mut list = g.both(v);
    list.retain(|&x| x as usize != v);
    list
}

/// Triadic census of a directed graph (Batagelj and Mrvar's subquadratic algorithm, as
/// NetworkX's `triadic_census`): the number of node triples of each of the sixteen
/// [`TRIAD_NAMES`] types. Self-loops are ignored.
pub fn triadic_census(snapshot: &Snapshot) -> Result<NodeMap<u128>> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let n = g.n();
    let nbrs: Vec<Vec<u32>> = (0..n).map(|v| others(&g, v)).collect();
    let mut census = [0u128; 16];
    let code = |v: usize, u: usize, w: usize| -> usize {
        let pairs = [
            (v, u, 1),
            (u, v, 2),
            (v, w, 4),
            (w, v, 8),
            (u, w, 16),
            (w, u, 32),
        ];
        pairs
            .iter()
            .filter(|&&(a, b, _)| g.has_edge(a, b))
            .map(|&(_, _, bit)| bit)
            .sum()
    };
    // The last pair whose union took each node, as one number of 64 bits (on every platform).
    let mut seen = vec![u64::MAX; n];
    for v in 0..n {
        for &u in &nbrs[v] {
            let u = u as usize;
            if u <= v {
                continue;
            }
            // The union of both neighborhoods, without u and v.
            g.tick_by(1 + (nbrs[v].len() + nbrs[u].len()) / 16);
            let mut union: Vec<usize> = Vec::new();
            let pair = u as u64 * n as u64 + v as u64;
            for &w in nbrs[v].iter().chain(&nbrs[u]) {
                let w = w as usize;
                if w != u && w != v && seen[w] != pair {
                    seen[w] = pair;
                    union.push(w);
                }
            }
            for &w in &union {
                let v_adjacent = nbrs[w].binary_search(&(v as u32)).is_ok();
                if u < w || (v < w && w < u && !v_adjacent) {
                    census[usize::from(TRICODES[code(v, u, w)]) - 1] += 1;
                }
            }
            let rest = (n - union.len() - 2) as u128;
            if g.has_edge(u, v) && g.has_edge(v, u) {
                census[2] += rest;
            } else {
                census[1] += rest;
            }
        }
    }
    let n = n as u128;
    let total = if n < 3 { 0 } else { n * (n - 1) * (n - 2) / 6 };
    census[0] = total - census[1..].iter().sum::<u128>();
    Ok(TRIAD_NAMES
        .iter()
        .zip(census)
        .map(|(&name, count)| (Arc::from(name), count))
        .collect())
}

/// Mutual tie weights of every node: neighbors in either direction (sorted, without the node
/// itself) with `a(u, v) + a(v, u)`, where `a` is the edge weight (1 if not `weighted`) or 0
/// without an edge.
struct Ties {
    nbrs: Vec<Vec<(u32, f64)>>,
    total: Vec<f64>,
    max: Vec<f64>,
}

impl Ties {
    fn new(g: &Frozen, weighted: bool) -> Ties {
        let a = |u: usize, v: usize| -> f64 {
            match g.weight(u, v) {
                Some(w) if weighted => w as f64,
                Some(_) => 1.0,
                None => 0.0,
            }
        };
        let nbrs: Vec<Vec<(u32, f64)>> = (0..g.n())
            .map(|u| {
                others(g, u)
                    .into_iter()
                    .map(|v| (v, a(u, v as usize) + a(v as usize, u)))
                    .collect()
            })
            .collect();
        let total = nbrs
            .iter()
            .map(|l| l.iter().map(|&(_, w)| w).sum())
            .collect();
        let max = nbrs
            .iter()
            .map(|l| l.iter().map(|&(_, w)| w).fold(0.0, f64::max))
            .collect();
        Ties { nbrs, total, max }
    }

    fn mutual(&self, u: usize, v: usize) -> f64 {
        let list = &self.nbrs[u];
        list.binary_search_by_key(&(v as u32), |&(x, _)| x)
            .map_or(0.0, |i| list[i].1)
    }

    /// `p(u, v)`: the share of `u`'s tie weight invested in `v`.
    fn share(&self, u: usize, v: usize) -> f64 {
        if self.total[u] == 0.0 {
            0.0
        } else {
            self.mutual(u, v) / self.total[u]
        }
    }

    /// `m(u, v)`: `u`'s tie to `v` relative to its strongest tie.
    fn marginal(&self, u: usize, v: usize) -> f64 {
        if self.max[u] == 0.0 {
            0.0
        } else {
            self.mutual(u, v) / self.max[u]
        }
    }

    fn local_constraint(&self, u: usize, v: usize) -> f64 {
        poll_by(1 + self.nbrs[u].len());
        let indirect: f64 = self.nbrs[u]
            .iter()
            .map(|&(w, _)| self.share(u, w as usize) * self.share(w as usize, v))
            .sum();
        (self.share(u, v) + indirect).powi(2)
    }
}

fn targets(g: &Frozen, nodes: Option<&[&str]>) -> Result<Vec<usize>> {
    match nodes {
        Some(ids) => g.indexes(ids),
        None => Ok((0..g.n()).collect()),
    }
}

/// Burt's local constraint of `u` on `v`: `(p(u, v) + sum over neighbors w of u of p(u, w) *
/// p(w, v))^2`, where `p(u, v)` is the share of `u`'s mutual tie weight (`a(u, v) + a(v, u)`,
/// edge weights if `weighted`) invested in `v`. Self-loops are ignored.
pub fn local_constraint(snapshot: &Snapshot, u: &str, v: &str, weighted: bool) -> Result<f64> {
    let g = snapshot.frozen();
    let (a, b) = (g.index(u)?, g.index(v)?);
    Ok(Ties::new(&g, weighted).local_constraint(a, b))
}

/// Burt's constraint of each node (all, or `nodes`): the sum of its local constraints on its
/// neighbors (in either direction). NaN for a node without neighbors other than itself;
/// self-loops are ignored. (NetworkX's pure-Python path also gives NaN for a directed node
/// without successors; its SciPy path agrees with this definition.)
pub fn constraint(
    snapshot: &Snapshot,
    nodes: Option<&[&str]>,
    weighted: bool,
) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    let ties = Ties::new(&g, weighted);
    Ok(to_map(
        &g,
        targets(&g, nodes)?.into_iter().map(|v| {
            let value = if ties.nbrs[v].is_empty() {
                f64::NAN
            } else {
                ties.nbrs[v]
                    .iter()
                    .map(|&(u, _)| ties.local_constraint(v, u as usize))
                    .sum()
            };
            (v, value)
        }),
    ))
}

/// Burt's effective size of each node (all, or `nodes`): the number of its neighbors minus
/// their redundancy, `sum over neighbors u of (1 - sum over neighbors w of p(v, w) * m(u, w))`
/// with `m(u, w)` the tie of `u` to `w` relative to `u`'s strongest tie. For undirected,
/// unweighted graphs this is Borgatti's `n - 2t/n` (`t` ties among the `n` neighbors), which
/// is what is computed there. NaN for a node without neighbors other than itself; self-loops
/// are ignored.
pub fn effective_size(
    snapshot: &Snapshot,
    nodes: Option<&[&str]>,
    weighted: bool,
) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    let ties = Ties::new(&g, weighted);
    let borgatti = !g.directed && !weighted;
    Ok(to_map(
        &g,
        targets(&g, nodes)?.into_iter().map(|v| {
            let nbrs = &ties.nbrs[v];
            let value = if nbrs.is_empty() {
                f64::NAN
            } else if borgatti {
                let k = nbrs.len();
                let mut ties_among = 0usize;
                for (i, &(a, _)) in nbrs.iter().enumerate() {
                    for &(b, _) in &nbrs[i + 1..] {
                        if g.has_edge(a as usize, b as usize) {
                            ties_among += 1;
                        }
                    }
                }
                k as f64 - 2.0 * ties_among as f64 / k as f64
            } else {
                nbrs.iter()
                    .map(|&(u, _)| {
                        g.tick_by(1 + nbrs.len());
                        let redundancy: f64 = nbrs
                            .iter()
                            .map(|&(w, _)| {
                                ties.share(v, w as usize) * ties.marginal(u as usize, w as usize)
                            })
                            .sum();
                        1.0 - redundancy
                    })
                    .sum()
            };
            (v, value)
        }),
    ))
}
