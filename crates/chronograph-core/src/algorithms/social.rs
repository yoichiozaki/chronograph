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

#[cfg(test)]
thread_local! {
    static ROW_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn census_scans_clique_rows_linearly_per_pair() {
    for n in [3usize, 8, 32] {
        let names: Vec<_> = (0..n).map(|i| i.to_string()).collect();
        let mut g = crate::graph::Graph::new(true);
        g.add_nodes(names.iter()).unwrap();
        for u in &names {
            g.add_edges(names.iter().filter(|&v| v != u).map(|v| (u, v, 1)))
                .unwrap();
        }
        ROW_COMPARISONS.set(0);
        let census = triadic_census(&g.commit("test")).unwrap();
        let arcs = n * (n - 1);
        assert_eq!(census["300"], (arcs * (n - 2) / 6) as u128);
        assert!(
            ROW_COMPARISONS.get() <= arcs * (n + 1),
            "n={n}: {}",
            ROW_COMPARISONS.get()
        );
    }
}

/// Two bits per neighbor: outgoing (1) and incoming (2), as in TRICODES. Clear only
/// the previous row so that switching rows takes no scan over unrelated vertices.
fn mark_row(g: &Frozen, v: usize, bits: &mut [u8], neighbors: &mut Vec<usize>) {
    for w in neighbors.drain(..) {
        bits[w] = 0;
    }
    for (row, flag) in [(g.out(v), 1), (g.inc(v), 2)] {
        for &w in row {
            let w = w as usize;
            #[cfg(test)]
            ROW_COMPARISONS.set(ROW_COMPARISONS.get() + 1);
            if w != v {
                if bits[w] == 0 {
                    neighbors.push(w);
                }
                bits[w] |= flag;
            }
        }
    }
}

/// Triadic census of a directed graph (Batagelj and Mrvar's subquadratic algorithm, as
/// NetworkX's `triadic_census`): the number of node triples of each of the sixteen
/// [`TRIAD_NAMES`] types. Self-loops are ignored.
pub fn triadic_census(snapshot: &Snapshot) -> Result<NodeMap<u128>> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let n = g.n();
    let mut census = [0u128; 16];
    let (mut from_v, mut from_u) = (vec![0; n], vec![0; n]);
    let (mut v_neighbors, mut u_neighbors) = (Vec::new(), Vec::new());
    for v in 0..n {
        mark_row(&g, v, &mut from_v, &mut v_neighbors);
        for &u in &v_neighbors {
            if u <= v {
                continue;
            }
            mark_row(&g, u, &mut from_u, &mut u_neighbors);
            g.tick_by(1 + (v_neighbors.len() + u_neighbors.len()) / 16);
            // Visit common neighbors only from v's row.
            let only_u = u_neighbors.iter().filter(|&&w| from_v[w] == 0);
            let mut rest = n - 2;
            for &w in v_neighbors.iter().chain(only_u) {
                if w == u || w == v {
                    continue;
                }
                rest -= 1;
                if u < w || (v < w && w < u && from_v[w] == 0) {
                    let code = from_v[u] | (from_v[w] << 2) | (from_u[w] << 4);
                    census[usize::from(TRICODES[usize::from(code)]) - 1] += 1;
                }
            }
            if from_v[u] == 3 {
                census[2] += rest as u128;
            } else {
                census[1] += rest as u128;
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
