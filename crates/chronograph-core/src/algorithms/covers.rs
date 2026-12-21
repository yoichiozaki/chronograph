//! Independent sets, vertex covers and dominating sets: seeded maximal independent sets, exact
//! maximum independent sets and minimum vertex covers (via maximum cliques of the complement),
//! the local-ratio 2-approximate vertex cover, and greedy dominating sets.

use std::sync::Arc;

use super::cliques::{max_clique_of, simple_adj};
use super::rng::Rng;
use super::{require_undirected, to_ids};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// A maximal independent set extending `nodes` (which must be independent): further nodes are
/// added in a random order drawn from `seed` until none can be added. Sorted.
pub fn maximal_independent_set(
    snapshot: &Snapshot,
    nodes: &[&str],
    seed: u64,
) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let mut rng = Rng::new(seed);
    let mut start = g.indexes(nodes)?;
    if start.is_empty() && n > 0 {
        start.push(rng.below(n as u64) as usize);
    }
    let mut blocked = vec![false; n];
    let mut chosen = vec![false; n];
    for &v in &start {
        chosen[v] = true;
    }
    for &v in &start {
        for &u in g.out(v) {
            if chosen[u as usize] {
                return Err(Error::InvalidArgument(format!(
                    "{:?} is not an independent set",
                    nodes
                )));
            }
            blocked[u as usize] = true;
        }
        blocked[v] = true;
    }
    let mut available: Vec<usize> = (0..n).filter(|&v| !blocked[v]).collect();
    while !available.is_empty() {
        let v = available[rng.below(available.len() as u64) as usize];
        chosen[v] = true;
        blocked[v] = true;
        for &u in g.out(v) {
            blocked[u as usize] = true;
        }
        available.retain(|&u| !blocked[u]);
    }
    Ok(to_ids(&g, (0..n).filter(|&v| chosen[v])))
}

/// A maximum independent set (exact: a maximum clique of the complement; exponential in the
/// worst case). Nodes with self-loops are never chosen. Sorted.
pub fn maximum_independent_set(snapshot: &Snapshot) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let adj = simple_adj(&g);
    let allowed: Vec<usize> = (0..n).filter(|&v| !g.has_self_loop(v)).collect();
    let mut pos = vec![usize::MAX; n];
    for (i, &v) in allowed.iter().enumerate() {
        pos[v] = i;
    }
    let mut comp: Vec<Vec<usize>> = vec![Vec::new(); allowed.len()];
    for (i, &v) in allowed.iter().enumerate() {
        let mut adjacent = vec![false; n];
        for &u in &adj[v] {
            adjacent[u] = true;
        }
        comp[i] = allowed
            .iter()
            .enumerate()
            .filter(|&(j, &u)| j != i && !adjacent[u])
            .map(|(j, _)| j)
            .collect();
    }
    let clique = max_clique_of(&comp);
    let mut chosen: Vec<usize> = clique.into_iter().map(|i| allowed[i]).collect();
    chosen.sort_unstable();
    Ok(to_ids(&g, chosen))
}

/// A minimum vertex cover (exact: the complement of a maximum independent set, plus every node
/// with a self-loop). Sorted.
pub fn minimum_vertex_cover(snapshot: &Snapshot) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    let independent = maximum_independent_set(snapshot)?;
    let mut inside = vec![false; g.n()];
    for v in &independent {
        if let Some(i) = g.find(v) {
            inside[i] = true;
        }
    }
    Ok(to_ids(&g, (0..g.n()).filter(|&v| !inside[v])))
}

/// A vertex cover at most twice the minimum (Bar-Yehuda–Even local ratio with unit costs,
/// NetworkX's `min_weighted_vertex_cover`), scanning edges in ID order. Sorted.
pub fn approximate_vertex_cover(snapshot: &Snapshot) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let mut cost = vec![1i64; g.n()];
    let mut cover = vec![false; g.n()];
    for (u, v, _) in g.edge_list() {
        if cover[u] || cover[v] {
            continue;
        }
        if cost[u] <= cost[v] {
            cover[u] = true;
            cost[v] -= cost[u];
        } else {
            cover[v] = true;
            cost[u] -= cost[v];
        }
    }
    Ok(to_ids(&g, (0..g.n()).filter(|&v| cover[v])))
}

/// Whether `nodes` covers every edge (each edge has an endpoint in it).
pub fn is_vertex_cover(snapshot: &Snapshot, nodes: &[&str]) -> Result<bool> {
    let g = snapshot.frozen();
    let mut inside = vec![false; g.n()];
    for v in g.indexes(nodes)? {
        inside[v] = true;
    }
    Ok(g.edge_list()
        .into_iter()
        .all(|(u, v, _)| inside[u] || inside[v]))
}

/// Whether no two of `nodes` are adjacent (a node with a self-loop is never independent).
pub fn is_independent_set(snapshot: &Snapshot, nodes: &[&str]) -> Result<bool> {
    let g = snapshot.frozen();
    let mut inside = vec![false; g.n()];
    for v in g.indexes(nodes)? {
        inside[v] = true;
    }
    Ok(g.edge_list()
        .into_iter()
        .all(|(u, v, _)| !(inside[u] && inside[v])))
}

/// A dominating set (every node is in it or adjacent to it; out-neighbors if directed): starts
/// from `start_with` (default the smallest node) and repeatedly adds the smallest undominated
/// node. Sorted.
pub fn dominating_set(snapshot: &Snapshot, start_with: Option<&str>) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    let n = g.n();
    if n == 0 {
        return Ok(Vec::new());
    }
    let start = start_with.map(|s| g.index(s)).transpose()?.unwrap_or(0);
    let mut dominated = vec![false; n];
    let mut chosen = vec![false; n];
    let add = |v: usize, dominated: &mut Vec<bool>, chosen: &mut Vec<bool>| {
        chosen[v] = true;
        dominated[v] = true;
        for &u in g.out(v) {
            dominated[u as usize] = true;
        }
    };
    add(start, &mut dominated, &mut chosen);
    for v in 0..n {
        if !dominated[v] {
            add(v, &mut dominated, &mut chosen);
        }
    }
    Ok(to_ids(&g, (0..n).filter(|&v| chosen[v])))
}

/// Whether every node is in `nodes` or adjacent to one of them (an out-neighbor if directed).
pub fn is_dominating_set(snapshot: &Snapshot, nodes: &[&str]) -> Result<bool> {
    let g = snapshot.frozen();
    let mut dominated = vec![false; g.n()];
    for v in g.indexes(nodes)? {
        dominated[v] = true;
        for &u in g.out(v) {
            dominated[u as usize] = true;
        }
    }
    Ok(dominated.into_iter().all(|d| d))
}

/// A small dominating set by the greedy set-cover heuristic (within a factor `ln n + 1` of
/// the minimum; NetworkX's `min_weighted_dominating_set` with unit weights): repeatedly the
/// node whose closed neighborhood contains the most undominated nodes, ties by ID. Sorted.
pub fn approximate_dominating_set(snapshot: &Snapshot) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let mut in_set = vec![false; n];
    let mut covered = vec![false; n];
    let mut left = n;
    while left > 0 {
        let gain = |v: usize| {
            usize::from(!covered[v])
                + g.out(v)
                    .iter()
                    .filter(|&&u| u as usize != v && !covered[u as usize])
                    .count()
        };
        let Some(best) = (0..n)
            .filter(|&v| !in_set[v])
            .max_by_key(|&v| (gain(v), std::cmp::Reverse(v)))
        else {
            break;
        };
        in_set[best] = true;
        for x in std::iter::once(best).chain(g.out(best).iter().map(|&u| u as usize)) {
            if !covered[x] {
                covered[x] = true;
                left -= 1;
            }
        }
    }
    Ok(to_ids(&g, (0..n).filter(|&v| in_set[v])))
}
