//! Link prediction scores for node pairs and node similarity (SimRank).
//!
//! The pair scores follow NetworkX: neighbor sets come from the undirected adjacency (a
//! self-loop makes a node its own neighbor), common neighbors exclude the pair itself, and
//! degrees count a self-loop twice. Without explicit pairs, every pair of distinct non-adjacent
//! nodes is scored, in ID order.

use std::sync::Arc;

use super::frozen::Frozen;
use super::memory::{self, square};
use super::operators::{complement_edges, missing_pairs};
use super::portable::ln;
use super::search::INF;
use super::{NodeMap, check_probability, require_undirected, to_ids, to_map};
use crate::cancel::{self, Large};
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
            let what = format!("a score for each of the {count} pairs without an edge");
            memory::check(
                0,
                count * (size_of::<(usize, usize)>() + bytes) as u128,
                format_args!("{what}"),
            )?;
            let mut out = memory::room(count, what)?;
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
    score: impl Fn(&Frozen, usize, usize) -> Result<f64>,
) -> Result<Vec<ScoredPair>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let pairs = pairs_of(&g, pairs, size_of::<ScoredPair>())?;
    let mut scored = Large::new(memory::room(pairs.len() as u128, "a score for each pair")?);
    for (u, v) in pairs {
        scored.push((g.id(u), g.id(v), score(&g, u, v)?));
    }
    Ok(scored.into_inner())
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
        Ok(if union == 0 {
            0.0
        } else {
            common as f64 / union as f64
        })
    })
}

/// Adamic–Adar index: the sum of `1 / ln(degree)` over common neighbors. `InvalidArgument` for a pair
/// `(u, u)` if `u` has a neighbor of degree 1, for which `1 / ln(1)` is undefined.
pub fn adamic_adar_index(
    snapshot: &Snapshot,
    pairs: Option<&[(&str, &str)]>,
) -> Result<Vec<ScoredPair>> {
    score_pairs(snapshot, pairs, |g, u, v| {
        let mut sum = 0.0;
        for w in common_list(g, u, v) {
            let degree = g.degree(w);
            if degree < 2 {
                return Err(Error::InvalidArgument(format!(
                    "the Adamic-Adar index of {:?} with itself is undefined: its neighbor {:?} has degree 1",
                    &*g.ids[u], &*g.ids[w]
                )));
            }
            sum += 1.0 / ln(degree as f64);
        }
        Ok(sum)
    })
}

/// Resource allocation index: the sum of `1 / degree` over common neighbors.
pub fn resource_allocation_index(
    snapshot: &Snapshot,
    pairs: Option<&[(&str, &str)]>,
) -> Result<Vec<ScoredPair>> {
    score_pairs(snapshot, pairs, |g, u, v| {
        // An empty sum is -0.0.
        Ok(common_list(g, u, v)
            .map(|w| 1.0 / g.degree(w) as f64)
            .sum::<f64>()
            + 0.0)
    })
}

/// Preferential attachment score `degree(u) * degree(v)`.
pub fn preferential_attachment(
    snapshot: &Snapshot,
    pairs: Option<&[(&str, &str)]>,
) -> Result<Vec<ScoredPair>> {
    score_pairs(snapshot, pairs, |g, u, v| {
        Ok(degree_product(g.degree(u), g.degree(v)))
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
/// in-neighbor counts by its edge weight instead of 1. `O(k m)` per iteration and `O(k^2)` memory
/// for the `k` nodes with edges, and `O(n^2)` for the result.
pub fn simrank_similarity(
    snapshot: &Snapshot,
    importance_factor: f64,
    max_iterations: u32,
    tolerance: f64,
    weighted: bool,
) -> Result<NodeMap<NodeMap<f64>>> {
    simrank_similarity_of(
        snapshot,
        None,
        None,
        importance_factor,
        max_iterations,
        tolerance,
        weighted,
    )
}

/// The row of `source`, the column of `target`, or where both meet, of [`simrank_similarity`]. The
/// iteration is that of all pairs, but the result holds only what is asked for.
pub fn simrank_similarity_of(
    snapshot: &Snapshot,
    source: Option<&str>,
    target: Option<&str>,
    importance_factor: f64,
    max_iterations: u32,
    tolerance: f64,
    weighted: bool,
) -> Result<NodeMap<NodeMap<f64>>> {
    let g = snapshot.frozen();
    let asked = |id: Option<&str>| -> Result<std::ops::Range<usize>> {
        Ok(match id {
            Some(id) => {
                let v = g.index(id)?;
                v..v + 1
            }
            None => 0..g.n(),
        })
    };
    let (rows, columns) = (asked(source)?, asked(target)?);
    check_probability("importance_factor", importance_factor)?;
    super::check_positive("tolerance", tolerance)?;
    let close = |old: f64, new: f64| (new - old).abs() <= tolerance * (1.0 + old.abs());
    let found = simrank(
        &g,
        (rows.len(), columns.len()),
        importance_factor,
        max_iterations,
        weighted,
        close,
    )?;
    let found = found.ok_or(Error::NoConvergence(max_iterations))?;
    let mut out = Large::new(NodeMap::new());
    for u in rows {
        let row = columns.clone().map(|v| (v, found.between(u, v)));
        out.insert(g.id(u), to_map(&g, row));
    }
    Ok(out.into_inner())
}

/// What [`simrank`] finds: a matrix for the nodes that have edges.
pub(super) struct Similarities {
    /// The row of each node, `usize::MAX` without edges.
    place: Vec<usize>,
    rows: usize,
    values: Vec<f64>,
}

impl Similarities {
    /// A node without edges is similar to itself only.
    pub(super) fn between(&self, u: usize, v: usize) -> f64 {
        match (self.place[u], self.place[v]) {
            _ if u == v => 1.0,
            (usize::MAX, _) | (_, usize::MAX) => 0.0,
            (a, b) => self.values[a * self.rows + b],
        }
    }
}

/// The similarities of [`simrank_similarity`], once `close` holds for every old and new value. None if
/// that takes more iterations. There has to be memory for a result with as many rows and columns as
/// `result` says, too.
pub(super) fn simrank(
    g: &Frozen,
    result: (usize, usize),
    importance_factor: f64,
    max_iterations: u32,
    weighted: bool,
    close: impl Fn(f64, f64) -> bool,
) -> Result<Option<Similarities>> {
    let n = g.n();
    let active: Vec<usize> = (0..n).filter(|&v| g.degree(v) > 0).collect();
    let k = active.len();
    let mut place = vec![usize::MAX; n];
    for (i, &v) in active.iter().enumerate() {
        place[v] = i;
    }
    let (rows, columns) = result;
    let bytes = rows as u128 * columns as u128 * size_of::<(Arc<str>, f64)>() as u128;
    memory::check(
        0,
        bytes.saturating_add(3 * size_of::<f64>() as u128 * k as u128 * k as u128),
        format_args!("the similarity of {k} nodes with edges, for {rows} x {columns} pairs,"),
    )?;
    // Normalized in-weights per active node: its in-neighbors and their shares.
    let shares: Vec<Vec<(usize, f64)>> = active
        .iter()
        .map(|&v| {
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
                .map(|(&u, &w)| {
                    let weight = if weighted { w as f64 } else { 1.0 };
                    (place[u as usize], weight / total)
                })
                .collect()
        })
        .collect();
    let mut sim = square(k, 0.0f64)?;
    for v in 0..k {
        sim[v * k + v] = 1.0;
    }
    let mut tmp = square(k, 0.0f64)?;
    let mut next = square(k, 0.0f64)?;
    let mut settled = n == 0;
    for _ in 0..max_iterations {
        if settled {
            break;
        }
        // tmp[a][v] = sum over b in I(v) of share(b) * sim[a][b]
        for a in 0..k {
            let row = &sim[a * k..(a + 1) * k];
            for v in 0..k {
                g.tick_by(1 + shares[v].len() / 64);
                tmp[a * k + v] = shares[v].iter().map(|&(b, s)| s * row[b]).sum();
            }
        }
        // next[u][v] = C * sum over a in I(u) of share(a) * tmp[a][v]
        for u in 0..k {
            for v in 0..k {
                g.tick_by(1 + shares[u].len() / 16);
                next[u * k + v] = if u == v {
                    1.0
                } else {
                    let sum: f64 = shares[u].iter().map(|&(a, s)| s * tmp[a * k + v]).sum();
                    // An empty sum is -0.0.
                    importance_factor * sum + 0.0
                };
            }
        }
        settled = sim.iter().zip(&next).all(|(&old, &new)| close(old, new));
        std::mem::swap(&mut sim, &mut next);
    }
    Ok(settled.then_some(Similarities {
        place,
        rows: k,
        values: sim,
    }))
}
