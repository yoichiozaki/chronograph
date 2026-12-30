//! Independent sets, vertex covers and dominating sets: seeded maximal independent sets, exact
//! maximum independent sets and minimum vertex covers (via maximum cliques of the complement),
//! the local-ratio 2-approximate vertex cover, and greedy dominating sets.

use std::sync::Arc;

use super::cliques::{max_clique_of, simple_adj};
use super::rng::Rng;
use super::{memory, require_undirected, to_ids};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// A maximal independent set extending `nodes` (which must be independent): further nodes are
/// added in a random order drawn from `seed` until none can be added. A node with a self-loop
/// is never independent, so it is never added (and rejected in `nodes`). Sorted.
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
    let loopless: Vec<usize> = (0..n).filter(|&v| !g.has_self_loop(v)).collect();
    if start.is_empty() && !loopless.is_empty() {
        start.push(loopless[rng.below(loopless.len() as u64) as usize]);
    }
    let mut blocked: Vec<bool> = (0..n).map(|v| g.has_self_loop(v)).collect();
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
        g.tick_by(available.len() / 64);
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
    let k = allowed.len();
    let joined: usize = allowed
        .iter()
        .map(|&v| adj[v].iter().filter(|&&u| pos[u] < k).count())
        .sum();
    let apart = k as u128 * k as u128 - (k + joined) as u128;
    let what = "the complement of the graph";
    memory::check(
        0,
        apart * size_of::<usize>() as u128,
        format_args!("{what}"),
    )?;
    let mut comp: Vec<Vec<usize>> = vec![Vec::new(); k];
    for (i, &v) in allowed.iter().enumerate() {
        g.tick_by(1 + n / 16);
        let mut adjacent = vec![false; n];
        for &u in &adj[v] {
            adjacent[u] = true;
        }
        let near = adj[v].iter().filter(|&&u| pos[u] < k).count();
        comp[i] = memory::room((k - 1 - near) as u128, what)?;
        comp[i].extend((0..k).filter(|&j| j != i && !adjacent[allowed[j]]));
    }
    let clique = max_clique_of(&comp)?;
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
/// node. Sorted. `NodeNotFound` for an unknown `start_with`, even on an empty graph.
pub fn dominating_set(snapshot: &Snapshot, start_with: Option<&str>) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    let n = g.n();
    let start = start_with.map(|s| g.index(s)).transpose()?;
    if n == 0 {
        return Ok(Vec::new());
    }
    let start = start.unwrap_or(0);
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::graph::Graph;

    fn snapshot(nodes: &[&str], edges: &[(&str, &str)]) -> Snapshot {
        let mut names: BTreeSet<&str> = nodes.iter().copied().collect();
        for &(u, v) in edges {
            names.extend([u, v]);
        }
        let mut g = Graph::undirected();
        g.add_nodes(names).unwrap();
        g.add_edges(edges.iter().map(|&(u, v)| (u, v, 1))).unwrap();
        g.commit("test")
    }

    fn strs(nodes: &[Arc<str>]) -> Vec<&str> {
        nodes.iter().map(|s| &**s).collect()
    }

    #[test]
    fn maximal_independent_sets_skip_nodes_with_self_loops() {
        let s = snapshot(&["b"], &[("a", "a")]);
        for seed in 0..32 {
            assert_eq!(
                strs(&maximal_independent_set(&s, &[], seed).unwrap()),
                ["b"]
            );
            assert_eq!(
                strs(&maximal_independent_set(&s, &["b"], seed).unwrap()),
                ["b"]
            );
            assert!(matches!(
                maximal_independent_set(&s, &["a"], seed),
                Err(Error::InvalidArgument(_))
            ));
        }
        let loops = snapshot(&[], &[("a", "a"), ("b", "b"), ("a", "b")]);
        assert!(maximal_independent_set(&loops, &[], 3).unwrap().is_empty());
        // Independent and maximal on random graphs with self-loops.
        let mut rng = Rng::new(104);
        for _ in 0..200 {
            let n = 1 + rng.below(7) as usize;
            let names: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            let mut edges = Vec::new();
            for u in 0..n {
                for v in u..n {
                    if rng.below(3) == 0 {
                        edges.push((refs[u], refs[v]));
                    }
                }
            }
            let s = snapshot(&refs, &edges);
            let set = maximal_independent_set(&s, &[], rng.next_u64()).unwrap();
            let set = strs(&set);
            assert!(is_independent_set(&s, &set).unwrap());
            for &v in &refs {
                let looped = edges.contains(&(v, v));
                let touches = edges
                    .iter()
                    .any(|&(a, b)| (a == v && set.contains(&b)) || (b == v && set.contains(&a)));
                assert!(
                    set.contains(&v) || looped || touches,
                    "{edges:?} {set:?} {v}"
                );
            }
        }
    }

    #[test]
    fn dominating_sets_check_the_start_on_empty_graphs() {
        let empty = snapshot(&[], &[]);
        assert!(dominating_set(&empty, None).unwrap().is_empty());
        assert_eq!(
            dominating_set(&empty, Some("missing")).unwrap_err(),
            Error::NodeNotFound("missing".into())
        );
        let s = snapshot(&["c"], &[("a", "b")]);
        assert_eq!(
            dominating_set(&s, Some("missing")).unwrap_err(),
            Error::NodeNotFound("missing".into())
        );
        assert_eq!(strs(&dominating_set(&s, Some("b")).unwrap()), ["b", "c"]);
        assert_eq!(strs(&dominating_set(&s, None).unwrap()), ["a", "c"]);
    }
}
