//! Vertex coloring: greedy coloring with the NetworkX strategies and exact chromatic numbers by
//! DSatur branch and bound. Undirected graphs; self-loops are ignored.

use super::cliques::{max_clique_of, simple_adj};
use super::frozen::Frozen;
use super::rng::Rng;
use super::{NodeMap, require_undirected, to_map};
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// Greedy coloring with nodes in `order`: each takes the smallest color unused by its colored
/// neighbors.
fn greedy(adj: &[Vec<usize>], order: &[usize]) -> Vec<usize> {
    let n = adj.len();
    let mut color = vec![usize::MAX; n];
    let mut seen = vec![usize::MAX; n + 1];
    let ticker = Ticker::new();
    for (step, &v) in order.iter().enumerate() {
        ticker.tick_by(1 + adj[v].len() / 64);
        for &u in &adj[v] {
            if color[u] != usize::MAX && color[u] <= n {
                seen[color[u]] = step;
            }
        }
        color[v] = (0..=n).find(|&c| seen[c] != step).unwrap_or(0);
    }
    color
}

fn bfs_or_dfs_order(adj: &[Vec<usize>], dfs: bool) -> Vec<usize> {
    let n = adj.len();
    let mut seen = vec![false; n];
    let mut order = Vec::with_capacity(n);
    let ticker = Ticker::new();
    for s in 0..n {
        if seen[s] {
            continue;
        }
        seen[s] = true;
        order.push(s);
        if dfs {
            let mut stack: Vec<(usize, usize)> = vec![(s, 0)];
            while let Some(&(v, pos)) = stack.last() {
                ticker.tick();
                if pos == adj[v].len() {
                    stack.pop();
                    continue;
                }
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
                let u = adj[v][pos];
                if !seen[u] {
                    seen[u] = true;
                    order.push(u);
                    stack.push((u, 0));
                }
            }
        } else {
            let mut head = order.len() - 1;
            while head < order.len() {
                ticker.tick();
                let v = order[head];
                head += 1;
                for &u in &adj[v] {
                    if !seen[u] {
                        seen[u] = true;
                        order.push(u);
                    }
                }
            }
        }
    }
    order
}

fn smallest_last(adj: &[Vec<usize>]) -> Vec<usize> {
    let mut order = super::cliques::degeneracy_order(adj);
    order.reverse();
    order
}

fn independent_set_order(adj: &[Vec<usize>]) -> Vec<usize> {
    let ticker = Ticker::new();
    let n = adj.len();
    let mut remaining = vec![true; n];
    let mut left = n;
    let mut order = Vec::with_capacity(n);
    while left > 0 {
        // A maximal independent set of the remaining graph: repeatedly the node of minimum
        // degree within the still-available nodes.
        let mut available = remaining.clone();
        let mut set = Vec::new();
        loop {
            ticker.tick_by(n / 32);
            let free = |v: usize| {
                ticker.tick();
                (adj[v].iter().filter(|&&u| available[u]).count(), v)
            };
            let pick = (0..n).filter(|&v| available[v]).min_by_key(|&v| free(v));
            let Some(v) = pick else { break };
            set.push(v);
            available[v] = false;
            for &u in &adj[v] {
                available[u] = false;
            }
        }
        for &v in &set {
            remaining[v] = false;
        }
        left -= set.len();
        order.extend(set);
    }
    order
}

fn dsatur_order(adj: &[Vec<usize>], deg: &[usize]) -> Vec<usize> {
    let ticker = Ticker::new();
    // NetworkX's saturation_largest_first: first the node of largest degree, then repeatedly
    // the uncolored node with the most distinct neighbor colors, ties by degree then ID.
    let n = adj.len();
    let mut color = vec![usize::MAX; n];
    let mut sat: Vec<std::collections::BTreeSet<usize>> = vec![Default::default(); n];
    let mut order = Vec::with_capacity(n);
    for step in 0..n {
        ticker.tick_by(1 + n / 16);
        let v = if step == 0 {
            (0..n)
                .max_by_key(|&v| (deg[v], std::cmp::Reverse(v)))
                .unwrap_or(0)
        } else {
            (0..n)
                .filter(|&v| color[v] == usize::MAX)
                .max_by_key(|&v| (sat[v].len(), deg[v], std::cmp::Reverse(v)))
                .unwrap_or(0)
        };
        let used: std::collections::BTreeSet<usize> = adj[v]
            .iter()
            .filter(|&&u| color[u] != usize::MAX)
            .map(|&u| color[u])
            .collect();
        let c = (0..).find(|c| !used.contains(c)).unwrap_or(0);
        color[v] = c;
        order.push(v);
        for &u in &adj[v] {
            sat[u].insert(c);
        }
    }
    order
}

/// Greedy coloring `{node: color}` (colors `0, 1, ...`). Strategies, as in NetworkX:
/// `"largest_first"` (default; decreasing degree), `"smallest_last"` (reverse degeneracy
/// order), `"independent_set"` (repeated maximal independent sets), `"random_sequential"`
/// (random order from `seed`), `"connected_sequential_bfs"`, `"connected_sequential_dfs"`
/// (traversal orders; `"connected_sequential"` is BFS) and `"saturation_largest_first"`
/// (DSatur). Ties are broken by ID.
pub fn greedy_color(snapshot: &Snapshot, strategy: &str, seed: u64) -> Result<NodeMap<usize>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let adj = simple_adj(&g);
    let n = adj.len();
    let order: Vec<usize> = match strategy {
        "largest_first" => {
            let mut o: Vec<usize> = (0..n).collect();
            // Degree counts a self-loop twice, as NetworkX's G.degree does.
            o.sort_by_key(|&v| std::cmp::Reverse(g.degree(v)));
            o
        }
        "smallest_last" => smallest_last(&adj),
        "independent_set" => independent_set_order(&adj),
        "random_sequential" => {
            let mut o: Vec<usize> = (0..n).collect();
            Rng::new(seed).shuffle(&mut o);
            o
        }
        "connected_sequential_bfs" | "connected_sequential" => bfs_or_dfs_order(&adj, false),
        "connected_sequential_dfs" => bfs_or_dfs_order(&adj, true),
        "saturation_largest_first" | "DSATUR" => {
            let deg: Vec<usize> = (0..n).map(|v| g.degree(v)).collect();
            dsatur_order(&adj, &deg)
        }
        other => {
            return Err(Error::InvalidArgument(format!(
                "unknown coloring strategy {other:?}"
            )));
        }
    };
    let color = greedy(&adj, &order);
    Ok(to_map(&g, color.into_iter().enumerate()))
}

/// Whether `coloring` assigns every node a color different from its neighbors' (self-loops
/// ignored). Nodes missing from the coloring make it invalid.
pub fn is_proper_coloring(snapshot: &Snapshot, coloring: &[(&str, usize)]) -> Result<bool> {
    let g = snapshot.frozen();
    let mut color = vec![None; g.n()];
    for (v, c) in coloring {
        color[g.index(v)?] = Some(*c);
    }
    if color.iter().any(Option::is_none) {
        return Ok(false);
    }
    Ok(g.edge_list()
        .into_iter()
        .all(|(u, v, _)| u == v || color[u] != color[v]))
}

/// Exact chromatic number by DSatur branch and bound (Brélaz; exponential in the worst case),
/// with a maximum clique as the lower bound. Undirected graphs only.
pub fn chromatic_number(snapshot: &Snapshot) -> Result<usize> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(exact_coloring(&g)?.0)
}

/// An optimal coloring `{node: color}` found by DSatur branch and bound.
pub fn optimal_coloring(snapshot: &Snapshot) -> Result<NodeMap<usize>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let (_, color) = exact_coloring(&g)?;
    Ok(to_map(&g, color.into_iter().enumerate()))
}

fn exact_coloring(g: &Frozen) -> Result<(usize, Vec<usize>)> {
    let ticker = Ticker::new();
    let adj = simple_adj(g);
    let n = adj.len();
    if n == 0 {
        return Ok((0, Vec::new()));
    }
    let clique = max_clique_of(&adj)?;
    let lower = clique.len().max(1);
    let deg: Vec<usize> = adj.iter().map(Vec::len).collect();
    let mut best_color = greedy(&adj, &dsatur_order(&adj, &deg));
    let mut best = best_color.iter().copied().max().map_or(0, |c| c + 1);
    if best == lower {
        return Ok((best, best_color));
    }
    // The clique's nodes need distinct colors: fixing them breaks symmetry.
    let mut color = vec![usize::MAX; n];
    for (c, &v) in clique.iter().enumerate() {
        color[v] = c;
    }
    let pick = |color: &[usize]| -> Option<usize> {
        (0..n).filter(|&v| color[v] == usize::MAX).max_by_key(|&v| {
            ticker.tick();
            let mut seen: Vec<usize> = adj[v]
                .iter()
                .filter(|&&u| color[u] != usize::MAX)
                .map(|&u| color[u])
                .collect();
            seen.sort_unstable();
            seen.dedup();
            (seen.len(), adj[v].len(), std::cmp::Reverse(v))
        })
    };
    // Frames: (node, next color to try, colors in use before the node). A frame resets its
    // node on every visit, so popping a child restores the state.
    let mut stack: Vec<(usize, usize, usize)> = Vec::new();
    if let Some(v) = pick(&color) {
        stack.push((v, 0, clique.len()));
    }
    'search: while let Some(frame) = stack.last_mut() {
        ticker.tick();
        let (v, before) = (frame.0, frame.2);
        color[v] = usize::MAX;
        // Colors below `before` reuse a color; `before` opens a new one, allowed only while the
        // total stays below the best found.
        let limit = (before + 1).min(best.saturating_sub(1));
        let mut chosen = None;
        while frame.1 < limit {
            let c = frame.1;
            frame.1 += 1;
            if adj[v].iter().all(|&u| color[u] != c) {
                chosen = Some(c);
                break;
            }
        }
        let Some(c) = chosen else {
            stack.pop();
            continue;
        };
        color[v] = c;
        let used = before.max(c + 1);
        match pick(&color) {
            Some(u) => stack.push((u, 0, used)),
            None => {
                best = used;
                best_color = color.clone();
                if best == lower {
                    break 'search;
                }
            }
        }
    }
    Ok((best, best_color))
}
