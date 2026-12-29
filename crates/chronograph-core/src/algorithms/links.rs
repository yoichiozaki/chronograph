//! Link prediction scores for node pairs and node similarity (SimRank).
//!
//! The pair scores follow NetworkX: neighbor sets come from the undirected adjacency (a
//! self-loop makes a node its own neighbor), common neighbors exclude the pair itself, and
//! degrees count a self-loop twice. Without explicit pairs, every pair of distinct non-adjacent
//! nodes is scored, in ID order.

use std::sync::Arc;

use super::frozen::Frozen;
use super::operators::{complement_edges, missing_pairs};
use super::portable::ln;
use super::search::INF;
use super::{NodeMap, check_memory, check_probability, require_undirected, square, to_ids, to_map};
use crate::cancel;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// A scored pair `(u, v, score)`.
pub type ScoredPair = (Arc<str>, Arc<str>, f64);

/// Resolves the pairs to score: the given ones, or all non-adjacent pairs `u < v`, for each of which
/// the caller needs `bytes` more.
fn pairs_of(
    g: &Frozen,
    pairs: Option<&[(&str, &str)]>,
    bytes: usize,
) -> Result<Vec<(usize, usize)>> {
    match pairs {
        Some(p) => p
            .iter()
            .map(|(u, v)| Ok((g.index(u)?, g.index(v)?)))
            .collect(),
        None => {
            let count = complement_edges(g);
            check_memory(
                count * (size_of::<(usize, usize)>() + bytes) as u128,
                format_args!("a score for each of the {count} pairs without an edge"),
            )?;
            let mut out = Vec::with_capacity(count as usize);
            out.extend(missing_pairs(g));
            Ok(out)
        }
    }
}

fn intersection(g: &Frozen, u: usize, v: usize) -> impl Iterator<Item = usize> + '_ {
    let (a, b) = (g.out(u), g.out(v));
    let (mut i, mut j) = (0, 0);
    std::iter::from_fn(move || {
        while i < a.len() && j < b.len() {
            match a[i].cmp(&b[j]) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    let w = a[i] as usize;
                    i += 1;
                    j += 1;
                    return Some(w);
                }
            }
        }
        None
    })
}

fn common_list(g: &Frozen, u: usize, v: usize) -> impl Iterator<Item = usize> + '_ {
    intersection(g, u, v).filter(move |&w| w != u && w != v)
}

fn score_pairs(
    snapshot: &Snapshot,
    pairs: Option<&[(&str, &str)]>,
    score: impl Fn(&Frozen, usize, usize) -> f64,
) -> Result<Vec<ScoredPair>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let pairs = pairs_of(&g, pairs, size_of::<ScoredPair>())?;
    let scored = pairs
        .into_iter()
        .map(|(u, v)| (g.id(u), g.id(v), score(&g, u, v)));
    Ok(cancel::collect(scored))
}

/// Common neighbors of `u` and `v` (excluding `u` and `v`), sorted. Undirected graphs only.
pub fn common_neighbors(snapshot: &Snapshot, u: &str, v: &str) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let (a, b) = (g.index(u)?, g.index(v)?);
    Ok(to_ids(&g, common_list(&g, a, b)))
}

/// Jaccard coefficient `|N(u) ∩ N(v)| / |N(u) ∪ N(v)|` (0 if both are empty); the
/// intersection counts common neighbors other than `u` and `v`, as in NetworkX.
pub fn jaccard_coefficient(
    snapshot: &Snapshot,
    pairs: Option<&[(&str, &str)]>,
) -> Result<Vec<ScoredPair>> {
    score_pairs(snapshot, pairs, |g, u, v| {
        let (a, b) = (g.out(u), g.out(v));
        let mut union = a.len() + b.len();
        let mut common = 0;
        for w in intersection(g, u, v) {
            union -= 1;
            common += usize::from(w != u && w != v);
        }
        if union == 0 {
            0.0
        } else {
            common as f64 / union as f64
        }
    })
}

/// Adamic–Adar index: the sum of `1 / ln(degree)` over common neighbors.
pub fn adamic_adar_index(
    snapshot: &Snapshot,
    pairs: Option<&[(&str, &str)]>,
) -> Result<Vec<ScoredPair>> {
    score_pairs(snapshot, pairs, |g, u, v| {
        common_list(g, u, v)
            .map(|w| 1.0 / ln(g.degree(w) as f64))
            .sum()
    })
}

/// Resource allocation index: the sum of `1 / degree` over common neighbors.
pub fn resource_allocation_index(
    snapshot: &Snapshot,
    pairs: Option<&[(&str, &str)]>,
) -> Result<Vec<ScoredPair>> {
    score_pairs(snapshot, pairs, |g, u, v| {
        common_list(g, u, v).map(|w| 1.0 / g.degree(w) as f64).sum()
    })
}

/// Preferential attachment score `degree(u) * degree(v)`.
pub fn preferential_attachment(
    snapshot: &Snapshot,
    pairs: Option<&[(&str, &str)]>,
) -> Result<Vec<ScoredPair>> {
    score_pairs(snapshot, pairs, |g, u, v| {
        degree_product(g.degree(u), g.degree(v))
    })
}

fn degree_product(a: usize, b: usize) -> f64 {
    (a as u128 * b as u128) as f64
}

#[test]
fn degree_products_are_not_limited_to_one_machine_word() {
    assert_eq!(degree_product(65536, 65536), 4294967296.0);
    let high = 1usize << (usize::BITS / 2);
    assert_eq!(degree_product(high, high), 2f64.powi(usize::BITS as i32));
}

/// Common-neighbor and centrality based parameterized algorithm (CCPA, Ahmad et al.):
/// `alpha * |CN(u, v)| + (1 - alpha) * n / d(u, v)` with hop distance `d` (`u != v`). An
/// unreachable pair scores only its common-neighbor term. Besides the `O(d(u) + d(v))`
/// intersection per pair, `alpha < 1` costs one breadth-first search per distinct first node,
/// which stops once that node's pairs are all reached and reuses one distance buffer
/// (`O(n)` memory); `alpha = 1` searches nothing.
pub fn common_neighbor_centrality(
    snapshot: &Snapshot,
    pairs: Option<&[(&str, &str)]>,
    alpha: f64,
) -> Result<Vec<ScoredPair>> {
    check_probability("alpha", alpha)?;
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let more = size_of::<u128>() + size_of::<usize>() + size_of::<ScoredPair>();
    let pairs = pairs_of(&g, pairs, more)?;
    if pairs.iter().any(|&(u, v)| u == v) {
        return Err(Error::InvalidArgument(
            "the CCPA score of a node with itself is undefined".into(),
        ));
    }
    let n = g.n() as f64;
    let mut dist_of = vec![INF; pairs.len()];
    if alpha < 1.0 {
        // The pairs of each first node, searched together.
        let mut order: Vec<usize> = (0..pairs.len()).collect();
        order.sort_by_key(|&i| pairs[i].0);
        let mut dist = vec![INF; g.n()];
        let mut wanted = vec![false; g.n()];
        let mut reached: Vec<usize> = Vec::new();
        for group in order.chunk_by(|&a, &b| pairs[a].0 == pairs[b].0) {
            let source = pairs[group[0]].0;
            let mut missing = 0;
            for &i in group {
                let v = pairs[i].1;
                if !std::mem::replace(&mut wanted[v], true) {
                    missing += 1;
                }
            }
            dist[source] = 0;
            reached.push(source);
            let mut head = 0;
            while head < reached.len() && missing > 0 {
                let x = reached[head];
                head += 1;
                for &y in g.out(x) {
                    let y = y as usize;
                    if dist[y] == INF {
                        dist[y] = dist[x] + 1;
                        reached.push(y);
                        if wanted[y] {
                            missing -= 1;
                        }
                    }
                }
            }
            for &i in group {
                dist_of[i] = dist[pairs[i].1];
                wanted[pairs[i].1] = false;
            }
            for x in reached.drain(..) {
                dist[x] = INF;
            }
        }
    }
    let scored = pairs.iter().zip(&dist_of).map(|(&(u, v), &d)| {
        let cn = common_list(&g, u, v).count() as f64;
        let score = if d == INF {
            alpha * cn
        } else {
            alpha * cn + (1.0 - alpha) * n / d as f64
        };
        (g.id(u), g.id(v), score)
    });
    Ok(cancel::collect(scored))
}

/// SimRank similarity of every pair of nodes (Jeh and Widom): `s(u, u) = 1` and
/// `s(u, v) = C / (|I(u)| |I(v)|) * sum over a in I(u), b in I(v) of s(a, b)`, where `I` are the
/// in-neighbors (neighbors if undirected) and `C` the importance factor. Jacobi iteration
/// until every entry changes by at most `tolerance * (1 + |old|)`; with `weighted` each
/// in-neighbor counts by its edge weight instead of 1. `O(n m)` per iteration, `O(n^2)` memory.
pub fn simrank_similarity(
    snapshot: &Snapshot,
    importance_factor: f64,
    max_iterations: u32,
    tolerance: f64,
    weighted: bool,
) -> Result<NodeMap<NodeMap<f64>>> {
    check_probability("importance_factor", importance_factor)?;
    super::check_positive("tolerance", tolerance)?;
    let close = |old: f64, new: f64| (new - old).abs() <= tolerance * (1.0 + old.abs());
    let sim = simrank(snapshot, importance_factor, max_iterations, weighted, close)?;
    let sim = sim.ok_or(Error::NoConvergence(max_iterations))?;
    let g = snapshot.frozen();
    let n = g.n();
    Ok(to_map(
        &g,
        (0..n).map(|u| (u, to_map(&g, (0..n).map(|v| (v, sim[u * n + v]))))),
    ))
}

/// The similarities of [`simrank_similarity`] as the rows of a matrix, once `close` holds for every old and new
/// value. None if that takes more iterations.
pub(super) fn simrank(
    snapshot: &Snapshot,
    importance_factor: f64,
    max_iterations: u32,
    weighted: bool,
    close: impl Fn(f64, f64) -> bool,
) -> Result<Option<Vec<f64>>> {
    let g = snapshot.frozen();
    let n = g.n();
    // Normalized in-weights per node: a node's in-neighbors and their shares.
    let shares: Vec<Vec<(usize, f64)>> = (0..n)
        .map(|v| {
            let (from, ws) = g.adj(v, g.directed);
            let total: f64 = if weighted {
                ws.iter().map(|&w| w as f64).sum()
            } else {
                from.len() as f64
            };
            if total == 0.0 {
                return Vec::new();
            }
            from.iter()
                .zip(ws)
                .map(|(&u, &w)| (u as usize, if weighted { w as f64 } else { 1.0 } / total))
                .collect()
        })
        .collect();
    let mut sim = square(n, 0.0f64, 3)?;
    for v in 0..n {
        sim[v * n + v] = 1.0;
    }
    let mut tmp = vec![0.0f64; n * n];
    let mut next = vec![0.0f64; n * n];
    if n == 0 {
        return Ok(Some(sim));
    }
    for _ in 0..max_iterations {
        // tmp[a][v] = sum over b in I(v) of share(b) * sim[a][b]
        for a in 0..n {
            let row = &sim[a * n..(a + 1) * n];
            for v in 0..n {
                g.tick_by(1 + shares[v].len() / 64);
                tmp[a * n + v] = shares[v].iter().map(|&(b, s)| s * row[b]).sum();
            }
        }
        // next[u][v] = C * sum over a in I(u) of share(a) * tmp[a][v]
        for u in 0..n {
            for v in 0..n {
                g.tick_by(1 + shares[u].len() / 16);
                next[u * n + v] = if u == v {
                    1.0
                } else {
                    importance_factor
                        * shares[u]
                            .iter()
                            .map(|&(a, s)| s * tmp[a * n + v])
                            .sum::<f64>()
                };
            }
        }
        let settled = sim.iter().zip(&next).all(|(&old, &new)| close(old, new));
        std::mem::swap(&mut sim, &mut next);
        if settled {
            return Ok(Some(sim));
        }
    }
    Ok(None)
}
