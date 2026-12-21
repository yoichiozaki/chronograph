//! Distance measures: eccentricity, diameter, radius, center, periphery, barycenter, average
//! shortest path length, the Wiener index and network efficiency.
//!
//! Measures built on eccentricities need a connected graph (strongly connected if directed)
//! and fail with [`Error::NotConnected`] otherwise. On undirected graphs they use the bounding
//! method of Takes and Kosters, which maintains lower and upper eccentricity bounds from a few
//! searches and usually avoids one search per node; directed graphs run one search per node.

use std::sync::Arc;

use super::frozen::Frozen;
use super::search::{INF, search};
use super::{NodeMap, not_connected, require_nodes, require_undirected, to_ids, to_map};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Goal {
    All,
    Diameter,
    Radius,
    Center,
    Periphery,
}

/// Outcome of the bounding search: per-node lower and upper eccentricity bounds, exact for
/// every node that the goal needs.
struct Bounds {
    lower: Vec<u128>,
    upper: Vec<u128>,
}

/// Eccentricity of one node from its search tree, `None` if some node is unreached.
fn ecc_from(dist: &[u128]) -> Option<u128> {
    let mut e = 0;
    for &d in dist {
        if d == INF {
            return None;
        }
        e = e.max(d);
    }
    Some(e)
}

/// Exact eccentricities of a directed graph: one search per node.
fn directed_eccentricities(g: &Frozen, weighted: bool) -> Result<Vec<u128>> {
    (0..g.n())
        .map(|v| {
            let tree = search(g, &[v], weighted, false, None, None);
            ecc_from(&tree.dist).ok_or_else(|| not_connected(g))
        })
        .collect()
}

/// Takes–Kosters bounding (undirected graphs): alternately searches from the candidate with
/// the smallest lower bound and the one with the largest upper bound (ties: higher degree,
/// then smaller ID) and drops candidates that can no longer affect `goal`.
fn bounding(g: &Frozen, weighted: bool, goal: Goal) -> Result<Bounds> {
    let n = g.n();
    let mut lower = vec![0u128; n];
    let mut upper = vec![INF; n];
    let mut candidates: Vec<usize> = (0..n).collect();
    let deg: Vec<usize> = (0..n).map(|v| g.degree(v)).collect();
    let (mut min_lower, mut max_lower, mut min_upper, mut max_upper) = (INF, 0u128, INF, 0u128);
    let mut high = false;
    let mut next_low = (0..n)
        .max_by_key(|&v| (deg[v], std::cmp::Reverse(v)))
        .unwrap_or(0);
    let mut next_high = next_low;
    while !candidates.is_empty() {
        let current = if high { next_high } else { next_low };
        high = !high;
        let tree = search(g, &[current], weighted, false, None, None);
        let ecc = ecc_from(&tree.dist).ok_or_else(|| not_connected(g))?;
        for &i in &candidates {
            let d = tree.dist[i];
            lower[i] = lower[i].max(d.max(ecc - d));
            upper[i] = upper[i].min(ecc + d);
            min_lower = min_lower.min(lower[i]);
            max_lower = max_lower.max(lower[i]);
            min_upper = min_upper.min(upper[i]);
            max_upper = max_upper.max(upper[i]);
        }
        candidates.retain(|&i| {
            if lower[i] == upper[i] {
                return false;
            }
            let ruled_out = match goal {
                Goal::All => false,
                Goal::Diameter => upper[i] <= max_lower && 2 * lower[i] >= max_upper,
                Goal::Radius => lower[i] >= min_upper && upper[i] < 2 * min_lower,
                Goal::Periphery => {
                    upper[i] < max_lower && (max_lower == max_upper || lower[i] > max_upper)
                }
                Goal::Center => {
                    lower[i] > min_upper && (min_lower == min_upper || upper[i] + 1 < 2 * min_lower)
                }
            };
            !ruled_out
        });
        let key_low = |i: usize| (lower[i], std::cmp::Reverse(deg[i]), i);
        let key_high = |i: usize| (std::cmp::Reverse(upper[i]), std::cmp::Reverse(deg[i]), i);
        if let Some(&v) = candidates.iter().min_by_key(|&&i| key_low(i)) {
            next_low = v;
        }
        if let Some(&v) = candidates.iter().min_by_key(|&&i| key_high(i)) {
            next_high = v;
        }
    }
    Ok(Bounds { lower, upper })
}

fn eccentricities(g: &Frozen, weighted: bool) -> Result<Vec<u128>> {
    if g.directed {
        directed_eccentricities(g, weighted)
    } else {
        Ok(bounding(g, weighted, Goal::All)?.lower)
    }
}

/// Eccentricity of every node: its largest distance to another node (out-distances if
/// directed). Empty for a graph without nodes; [`Error::NotConnected`] if some node cannot
/// reach another.
pub fn eccentricity(snapshot: &Snapshot, weighted: bool) -> Result<NodeMap<u128>> {
    let g = snapshot.frozen();
    let ecc = eccentricities(&g, weighted)?;
    Ok(to_map(&g, ecc.into_iter().enumerate()))
}

/// Eccentricity of the node `v` alone: its largest distance to another node, from one search.
/// Only `v` must reach every node ([`Error::NotConnected`] otherwise); other nodes need not
/// reach it, as they must for [`eccentricity`] of every node.
pub fn node_eccentricity(snapshot: &Snapshot, v: &str, weighted: bool) -> Result<u128> {
    let g = snapshot.frozen();
    let v = g.index(v)?;
    let tree = search(&g, &[v], weighted, false, None, None);
    ecc_from(&tree.dist).ok_or_else(|| not_connected(&g))
}

/// Largest eccentricity.
pub fn diameter(snapshot: &Snapshot, weighted: bool) -> Result<u128> {
    let g = snapshot.frozen();
    require_nodes(&g, "the diameter")?;
    if g.directed {
        return Ok(directed_eccentricities(&g, weighted)?
            .into_iter()
            .max()
            .unwrap_or(0));
    }
    let b = bounding(&g, weighted, Goal::Diameter)?;
    Ok(b.lower.into_iter().max().unwrap_or(0))
}

/// Smallest eccentricity.
pub fn radius(snapshot: &Snapshot, weighted: bool) -> Result<u128> {
    let g = snapshot.frozen();
    require_nodes(&g, "the radius")?;
    if g.directed {
        return Ok(directed_eccentricities(&g, weighted)?
            .into_iter()
            .min()
            .unwrap_or(0));
    }
    let b = bounding(&g, weighted, Goal::Radius)?;
    Ok(b.upper.into_iter().min().unwrap_or(0))
}

/// Nodes whose eccentricity equals the radius, sorted.
pub fn center(snapshot: &Snapshot, weighted: bool) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_nodes(&g, "the center")?;
    let ecc = if g.directed {
        directed_eccentricities(&g, weighted)?
    } else {
        bounding(&g, weighted, Goal::Center)?.upper
    };
    let r = ecc.iter().copied().min().unwrap_or(0);
    Ok(to_ids(&g, (0..g.n()).filter(|&v| ecc[v] == r)))
}

/// Nodes whose eccentricity equals the diameter, sorted.
pub fn periphery(snapshot: &Snapshot, weighted: bool) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_nodes(&g, "the periphery")?;
    let ecc = if g.directed {
        directed_eccentricities(&g, weighted)?
    } else {
        bounding(&g, weighted, Goal::Periphery)?.lower
    };
    let d = ecc.iter().copied().max().unwrap_or(0);
    Ok(to_ids(&g, (0..g.n()).filter(|&v| ecc[v] == d)))
}

/// Sum of distances from every node to all others, [`Error::NotConnected`] if one is
/// unreachable. One search per node.
fn distance_sums(g: &Frozen, weighted: bool) -> Result<Vec<u128>> {
    (0..g.n())
        .map(|v| {
            let tree = search(g, &[v], weighted, false, None, None);
            let mut sum = 0u128;
            for &d in &tree.dist {
                if d == INF {
                    return Err(not_connected(g));
                }
                sum += d;
            }
            Ok(sum)
        })
        .collect()
}

/// Nodes minimizing the sum of distances to all other nodes (the median), sorted.
pub fn barycenter(snapshot: &Snapshot, weighted: bool) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_nodes(&g, "the barycenter")?;
    let sums = distance_sums(&g, weighted)?;
    let best = sums.iter().copied().min().unwrap_or(0);
    Ok(to_ids(&g, (0..g.n()).filter(|&v| sums[v] == best)))
}

/// Mean distance over all ordered pairs of distinct nodes (0 for a single node).
pub fn average_shortest_path_length(snapshot: &Snapshot, weighted: bool) -> Result<f64> {
    let g = snapshot.frozen();
    require_nodes(&g, "the average shortest path length")?;
    let n = g.n();
    if n == 1 {
        return Ok(0.0);
    }
    let total: u128 = distance_sums(&g, weighted)?.into_iter().sum();
    Ok(total as f64 / (n * (n - 1)) as f64)
}

/// Sum of the distances between all pairs of nodes (unordered pairs if undirected), `None` if
/// some pair is disconnected (an infinite index).
pub fn wiener_index(snapshot: &Snapshot, weighted: bool) -> Result<Option<u128>> {
    let g = snapshot.frozen();
    require_nodes(&g, "the Wiener index")?;
    match distance_sums(&g, weighted) {
        Ok(sums) => {
            let total: u128 = sums.into_iter().sum();
            Ok(Some(if g.directed { total } else { total / 2 }))
        }
        Err(Error::NotConnected(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Sum of `1/d(u, v)` in hops over ordered pairs of distinct nodes of a CSR graph
/// (unreachable pairs add 0).
fn efficiency_sum(off: &[usize], to: &[u32]) -> f64 {
    let n = off.len() - 1;
    let mut total = 0.0;
    let mut dist = vec![u32::MAX; n];
    let mut queue: Vec<u32> = Vec::with_capacity(n);
    for s in 0..n {
        dist.iter_mut().for_each(|d| *d = u32::MAX);
        dist[s] = 0;
        queue.clear();
        queue.push(s as u32);
        let mut head = 0;
        while head < queue.len() {
            let x = queue[head] as usize;
            head += 1;
            for &y in &to[off[x]..off[x + 1]] {
                if dist[y as usize] == u32::MAX {
                    dist[y as usize] = dist[x] + 1;
                    total += 1.0 / f64::from(dist[y as usize]);
                    queue.push(y);
                }
            }
        }
    }
    total
}

/// Efficiency of a pair: `1 / d(u, v)` in hops, 0 if `v` is unreachable. Undirected graphs
/// only; `u` and `v` must differ.
pub fn efficiency(snapshot: &Snapshot, u: &str, v: &str) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let (a, b) = (g.index(u)?, g.index(v)?);
    if a == b {
        return Err(Error::InvalidArgument(
            "the efficiency of a node with itself is undefined".into(),
        ));
    }
    let tree = search(&g, &[a], false, false, None, Some(b));
    Ok(if tree.dist[b] == INF {
        0.0
    } else {
        1.0 / tree.dist[b] as f64
    })
}

/// Average efficiency over all ordered pairs of distinct nodes (Latora–Marchiori), in hops; 0
/// for fewer than two nodes. Undirected graphs only.
pub fn global_efficiency(snapshot: &Snapshot) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    if n < 2 {
        return Ok(0.0);
    }
    let (off, to) = g.out_csr();
    Ok(efficiency_sum(off, to) / (n * (n - 1)) as f64)
}

/// Mean over all nodes of the global efficiency of the subgraph induced by the node's
/// neighbors (which includes the node itself when it has a self-loop). Undirected graphs only.
pub fn local_efficiency(snapshot: &Snapshot) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    require_nodes(&g, "the local efficiency")?;
    let n = g.n();
    let mut local = vec![u32::MAX; n];
    let mut total = 0.0;
    let (mut off, mut to) = (Vec::new(), Vec::new());
    for v in 0..n {
        let members = g.out(v);
        let k = members.len();
        if k < 2 {
            continue;
        }
        for (i, &x) in members.iter().enumerate() {
            local[x as usize] = i as u32;
        }
        off.clear();
        to.clear();
        off.push(0);
        for &x in members {
            to.extend(
                g.out(x as usize)
                    .iter()
                    .map(|&y| local[y as usize])
                    .filter(|&j| j != u32::MAX),
            );
            off.push(to.len());
        }
        total += efficiency_sum(&off, &to) / (k * (k - 1)) as f64;
        for &x in members {
            local[x as usize] = u32::MAX;
        }
    }
    Ok(total / n as f64)
}
