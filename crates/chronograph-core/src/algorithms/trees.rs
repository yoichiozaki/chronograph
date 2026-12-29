//! Trees and forests: recognition, maximum spanning forests, spanning tree counts (Kirchhoff),
//! optimum branchings and arborescences (Chu–Liu/Edmonds) and approximate Steiner trees
//! (Mehlhorn; Kou, Markowsky and Berman).

use super::components::weak_components;
use super::determinant::{Arcs, arborescences};
use super::frozen::{Frozen, NONE};
use super::search::{INF, search};
use super::{require_directed, require_nodes, require_undirected, square};
use crate::bigint::BigInt;
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
pub use crate::structure::WeightedEdge;

/// Whether the graph is a tree: connected (weakly, if directed) with `n - 1` edges.
/// `InvalidArgument` without nodes.
pub fn is_tree(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_nodes(&g, "a tree")?;
    Ok(g.edges == g.n() - 1 && weak_components(&g).len() == 1)
}

/// Whether every (weakly) connected component is a tree. `InvalidArgument` without nodes.
pub fn is_forest(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_nodes(&g, "a forest")?;
    Ok(g.edges + weak_components(&g).len() == g.n())
}

/// Whether a directed graph is an arborescence: a tree whose nodes have in-degree at most one.
pub fn is_arborescence(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    Ok(is_tree(snapshot)? && (0..g.n()).all(|v| g.inc(v).len() <= 1))
}

/// Whether a directed graph is a branching: a forest whose nodes have in-degree at most one.
pub fn is_branching(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    Ok(is_forest(snapshot)? && (0..g.n()).all(|v| g.inc(v).len() <= 1))
}

struct Dsu(Vec<usize>);

impl Dsu {
    fn new(n: usize) -> Self {
        Dsu((0..n).collect())
    }
    fn find(&mut self, mut x: usize) -> usize {
        while self.0[x] != x {
            self.0[x] = self.0[self.0[x]];
            x = self.0[x];
        }
        x
    }
    fn union(&mut self, a: usize, b: usize) -> bool {
        let (a, b) = (self.find(a), self.find(b));
        if a == b {
            return false;
        }
        self.0[a.max(b)] = a.min(b);
        true
    }
}

fn to_weighted(g: &Frozen, edges: Vec<(usize, usize, u64)>) -> Vec<WeightedEdge> {
    edges
        .into_iter()
        .map(|(u, v, w)| (g.id(u), g.id(v), w))
        .collect()
}

/// Kruskal over the given edge order.
fn kruskal(
    n: usize,
    edges: impl IntoIterator<Item = (usize, usize, u64)>,
) -> Vec<(usize, usize, u64)> {
    let mut dsu = Dsu::new(n);
    let ticker = Ticker::new();
    let mut out: Vec<(usize, usize, u64)> = edges
        .into_iter()
        .inspect(|_| ticker.tick())
        .filter(|&(u, v, _)| u != v && dsu.union(u, v))
        .collect();
    cancel::sort(&mut out);
    out
}

/// Maximum spanning forest of an undirected graph (Kruskal on descending weights; ties by
/// `(u, v)` ID order), as `(u, v, weight)` with `u <= v`, sorted.
pub fn maximum_spanning_forest(snapshot: &Snapshot) -> Result<Vec<WeightedEdge>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let mut edges = g.edge_list();
    cancel::sort_by(&mut edges, |a, b| (b.2, a.0, a.1).cmp(&(a.2, b.0, b.1)));
    Ok(to_weighted(&g, kruskal(g.n(), edges)))
}

/// Number of spanning trees (Kirchhoff's matrix-tree theorem), or for a directed graph the
/// number of spanning arborescences rooted at `root` (Tutte), which is then required. With
/// `weighted`, the sum over spanning trees of the product of their weights. Self-loops are
/// ignored. 0 when some node cannot be reached from the root (along edges of positive weight
/// when `weighted`).
///
/// The count is computed exactly, whatever the weights, and rounded once to the nearest `f64`:
/// for an undirected graph it is the same for every `root`. `Overflow` if it exceeds the `f64`
/// range. `O(n^3)` for every 62 bits of the count, which is at most 17 times.
pub fn number_of_spanning_trees(
    snapshot: &Snapshot,
    root: Option<&str>,
    weighted: bool,
) -> Result<f64> {
    let g = snapshot.frozen();
    require_nodes(&g, "the number of spanning trees")?;
    let n = g.n();
    let r = match (g.directed, root) {
        (true, None) => {
            return Err(Error::InvalidArgument(
                "a root is required for directed graphs".into(),
            ));
        }
        (true, Some(r)) => g.index(r)?,
        (false, Some(r)) => g.index(r)?,
        (false, None) => 0,
    };
    // Without a spanning tree (arborescence) the count is 0. Weight-0 edges add nothing to a
    // weighted count.
    let mut seen = vec![false; n];
    let mut stack = vec![r];
    seen[r] = true;
    while let Some(x) = stack.pop() {
        for (&y, &w) in g.out(x).iter().zip(g.out_w(x)) {
            let y = y as usize;
            if !seen[y] && (!weighted || w > 0) {
                seen[y] = true;
                stack.push(y);
            }
        }
    }
    if seen.contains(&false) {
        return Ok(0.0);
    }
    // Spanning trees are arborescences out of the root in the graph with both arcs of every
    // edge.
    let m = n - 1;
    let index = |v: usize| if v < r { v } else { v - 1 };
    // The estimate has a matrix of numbers twice as large at the same time.
    let mut arcs = Arcs {
        into: square(m, 0, 3)?,
        from_root: vec![0; m],
    };
    for (u, v, w) in g.edge_list() {
        let w = if weighted { w } else { 1 };
        for (tail, head) in [(u, v), (v, u)]
            .into_iter()
            .take(2 - usize::from(g.directed))
        {
            if tail == head || head == r {
                continue;
            }
            if tail == r {
                arcs.from_root[index(head)] = w;
            } else {
                arcs.into[index(head) * m + index(tail)] = w;
            }
        }
    }
    // Integers just above (2^53 - 1) * 2^971 still round to f64::MAX.
    match arborescences(&arcs) {
        Ok(count) if count <= BigInt::from((1u64 << 53) - 1).shl(971) => Ok(count.to_f64()),
        _ => Err(Error::Overflow("spanning tree count")),
    }
}

/// Minimum arborescence rooted at `root` over `arcs` (`(u, v, cost)`) of a graph with `n`
/// nodes by iterated cycle contraction (Chu–Liu/Edmonds, `O(n m)`); ties prefer smaller arc
/// indexes. Returns the indexes of the chosen arcs, `None` if some node is unreachable.
fn edmonds(n: usize, root: usize, arcs: &[(usize, usize, i128)]) -> Option<Vec<usize>> {
    let ticker = Ticker::new();
    struct Level {
        /// Arcs of this level as (u, v, cost, index of the arc in the previous level).
        arcs: Vec<(usize, usize, i128, usize)>,
        /// Selected incoming arc (index into `arcs`) of every node.
        sel: Vec<usize>,
        /// Node of the next level that each node belongs to.
        comp: Vec<usize>,
        /// Members of each contracted cycle of the next level (empty for plain nodes).
        cycles: Vec<Vec<usize>>,
    }
    let mut levels: Vec<Level> = Vec::new();
    let mut cur_arcs: Vec<(usize, usize, i128, usize)> = arcs
        .iter()
        .enumerate()
        .map(|(i, &(u, v, c))| (u, v, c, i))
        .collect();
    let (mut size, mut root) = (n, root);
    let final_sel: Vec<usize> = loop {
        ticker.tick_by(1 + (cur_arcs.len() + size) / 32);
        let mut sel = vec![usize::MAX; size];
        for (i, &(u, v, c, _)) in cur_arcs.iter().enumerate() {
            ticker.tick();
            if u == v || v == root {
                continue;
            }
            if sel[v] == usize::MAX || c < cur_arcs[sel[v]].2 {
                sel[v] = i;
            }
        }
        if (0..size).any(|v| v != root && sel[v] == usize::MAX) {
            return None;
        }
        // Find cycles of the selected arcs by walking up the selected parents.
        let mut comp = vec![usize::MAX; size];
        let mut state = vec![0u8; size];
        let mut cycles: Vec<Vec<usize>> = Vec::new();
        for s in 0..size {
            if state[s] != 0 {
                continue;
            }
            let mut walk = Vec::new();
            let mut v = s;
            while state[v] == 0 {
                state[v] = 1;
                walk.push(v);
                if v == root {
                    break;
                }
                v = cur_arcs[sel[v]].0;
            }
            if v != root
                && state[v] == 1
                && let Some(pos) = walk.iter().position(|&x| x == v)
            {
                let cycle: Vec<usize> = walk[pos..].to_vec();
                for &x in &cycle {
                    comp[x] = cycles.len();
                }
                cycles.push(cycle);
            }
            for &x in &walk {
                state[x] = 2;
            }
        }
        if cycles.is_empty() {
            break sel;
        }
        let mut next = cycles.len();
        let mut plain_cycles = cycles;
        for v in 0..size {
            if comp[v] == usize::MAX {
                comp[v] = next;
                next += 1;
                plain_cycles.push(Vec::new());
            }
        }
        let new_arcs: Vec<(usize, usize, i128, usize)> = cur_arcs
            .iter()
            .enumerate()
            .filter_map(|(i, &(u, v, c, _))| {
                let (cu, cv) = (comp[u], comp[v]);
                if cu == cv {
                    return None;
                }
                let adjust = if plain_cycles[cv].is_empty() {
                    0
                } else {
                    cur_arcs[sel[v]].2
                };
                Some((cu, cv, c - adjust, i))
            })
            .collect();
        let new_root = comp[root];
        levels.push(Level {
            arcs: std::mem::replace(&mut cur_arcs, new_arcs),
            sel,
            comp,
            cycles: plain_cycles,
        });
        size = next;
        root = new_root;
    };
    // Expand: chosen arcs of the top level, mapped down level by level.
    let mut chosen: Vec<usize> = (0..size)
        .filter(|&v| v != root)
        .map(|v| final_sel[v])
        .collect();
    let mut arcs_here = cur_arcs;
    while let Some(level) = levels.pop() {
        ticker.tick_by(1 + (chosen.len() + level.cycles.len()) / 32);
        let mut picked: Vec<usize> = chosen.iter().map(|&i| arcs_here[i].3).collect();
        // Each contracted cycle is entered by exactly one picked arc; keep the cycle's other arcs.
        let mut entered = vec![usize::MAX; level.cycles.len()];
        for &i in &picked {
            let v = level.arcs[i].1;
            entered[level.comp[v]] = v;
        }
        for (c, members) in level.cycles.iter().enumerate() {
            for &x in members {
                if x != entered[c] {
                    picked.push(level.sel[x]);
                }
            }
        }
        chosen = picked;
        arcs_here = level.arcs;
    }
    let mut out: Vec<usize> = chosen.into_iter().map(|i| arcs_here[i].3).collect();
    out.sort_unstable();
    Some(out)
}

fn arborescence(g: &Frozen, root: Option<&str>, maximize: bool) -> Result<Vec<WeightedEdge>> {
    let n = g.n();
    let root = root.map(|r| g.index(r)).transpose()?;
    let edges: Vec<(usize, usize, u64)> = g.edge_list();
    let top: i128 = edges
        .iter()
        .map(|&(_, _, w)| i128::from(w))
        .max()
        .unwrap_or(0);
    let cost = |w: u64| {
        let w = i128::from(w);
        if maximize { top - w } else { w }
    };
    if let Some(root) = root {
        let arcs: Vec<(usize, usize, i128)> =
            edges.iter().map(|&(u, v, w)| (u, v, cost(w))).collect();
        let chosen = edmonds(n, root, &arcs)
            .ok_or_else(|| Error::NotConnected("the root does not reach every node".into()))?;
        return Ok(to_weighted(
            g,
            chosen.into_iter().map(|i| edges[i]).collect(),
        ));
    }
    // Super root n: an arc n -> v costs more than any arborescence of the graph itself, so an
    // optimum uses exactly one of them whenever a spanning arborescence exists.
    let big = (n as i128 + 1) * (top + 1);
    let mut arcs: Vec<(usize, usize, i128)> = (0..n).map(|v| (n, v, big)).collect();
    arcs.extend(edges.iter().map(|&(u, v, w)| (u, v, cost(w))));
    let chosen = edmonds(n + 1, n, &arcs).unwrap_or_default();
    if chosen.iter().filter(|&&i| i < n).count() != 1 || n == 0 {
        return Err(Error::InvalidArgument(
            "the graph has no spanning arborescence".into(),
        ));
    }
    let picked: Vec<(usize, usize, u64)> = chosen
        .into_iter()
        .filter(|&i| i >= n)
        .map(|i| edges[i - n])
        .collect();
    Ok(to_weighted(g, picked))
}

/// Minimum-weight spanning arborescence of a directed graph (Chu–Liu/Edmonds), as
/// `(u, v, weight)` sorted: over every root (`InvalidArgument` if none exists), or the one of
/// least weight from `root` (`NotConnected` if it does not reach every node).
pub fn minimum_spanning_arborescence(
    snapshot: &Snapshot,
    root: Option<&str>,
) -> Result<Vec<WeightedEdge>> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    arborescence(&g, root, false)
}

/// Maximum-weight spanning arborescence of a directed graph, over every root or from `root`, with
/// the errors of [`minimum_spanning_arborescence`].
pub fn maximum_spanning_arborescence(
    snapshot: &Snapshot,
    root: Option<&str>,
) -> Result<Vec<WeightedEdge>> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    arborescence(&g, root, true)
}

/// Maximum-weight branching of a directed graph (Edmonds): a forest of arborescences with the
/// largest total weight, with `root` the largest one in which no edge enters that node. It need
/// not reach every node. Edges of weight 0 are never needed and are left out.
pub fn maximum_branching(snapshot: &Snapshot, root: Option<&str>) -> Result<Vec<WeightedEdge>> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let n = g.n();
    let root = root.map(|r| g.index(r)).transpose()?;
    let mut edges = g.edge_list();
    edges.retain(|&(_, v, _)| Some(v) != root);
    // Super root n with free arcs to every node; minimizing -w picks the heaviest branching.
    let mut arcs: Vec<(usize, usize, i128)> = (0..n).map(|v| (n, v, 0)).collect();
    arcs.extend(edges.iter().map(|&(u, v, w)| (u, v, -i128::from(w))));
    let chosen = edmonds(n + 1, n, &arcs).unwrap_or_default();
    let picked: Vec<(usize, usize, u64)> = chosen
        .into_iter()
        .filter(|&i| i >= n)
        .map(|i| edges[i - n])
        .collect();
    Ok(to_weighted(&g, picked))
}

/// Removes non-terminal leaves repeatedly from an edge set; returns the remaining edges.
fn prune(n: usize, edges: Vec<(usize, usize, u64)>, terminal: &[bool]) -> Vec<(usize, usize, u64)> {
    let ticker = Ticker::new();
    let mut deg = vec![0usize; n];
    for &(u, v, _) in &edges {
        deg[u] += 1;
        deg[v] += 1;
    }
    let mut alive = vec![true; edges.len()];
    loop {
        ticker.tick_by(1 + edges.len() / 32);
        let mut changed = false;
        for (i, &(u, v, _)) in edges.iter().enumerate() {
            if alive[i] && ((deg[u] == 1 && !terminal[u]) || (deg[v] == 1 && !terminal[v])) {
                alive[i] = false;
                deg[u] -= 1;
                deg[v] -= 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    edges
        .into_iter()
        .zip(alive)
        .filter_map(|(e, a)| a.then_some(e))
        .collect()
}

/// Approximate minimum Steiner tree of an undirected graph: a tree connecting `terminals`.
/// `method` is `"mehlhorn"` (default; one multi-source search, `O((n + m) log n)`) or `"kou"`
/// (metric closure over the terminals, one search per terminal). Both are within
/// `2 (1 - 1/l)` of optimal for `l` leaves. Edges as `(u, v, weight)` with `u <= v`, sorted;
/// `NotConnected` if the terminals are not in one component, `InvalidArgument` for another
/// method (whatever the terminals).
pub fn steiner_tree(
    snapshot: &Snapshot,
    terminals: &[&str],
    method: Option<&str>,
) -> Result<Vec<WeightedEdge>> {
    enum Method {
        Mehlhorn,
        Kou,
    }
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let method = match method.unwrap_or("mehlhorn") {
        "mehlhorn" => Method::Mehlhorn,
        "kou" => Method::Kou,
        other => {
            return Err(Error::InvalidArgument(format!(
                "method must be \"mehlhorn\" or \"kou\", not {other:?}"
            )));
        }
    };
    let n = g.n();
    let mut terms = g.indexes(terminals)?;
    terms.sort_unstable();
    terms.dedup();
    let mut is_term = vec![false; n];
    for &t in &terms {
        is_term[t] = true;
    }
    if terms.len() <= 1 {
        return Ok(Vec::new());
    }
    let path_edges =
        |tree: &super::search::Tree, mut v: usize, out: &mut Vec<(usize, usize, u64)>| {
            while tree.pred[v] != NONE {
                let p = tree.pred[v] as usize;
                out.push((p.min(v), p.max(v), g.weight(p, v).unwrap_or(0)));
                v = p;
            }
        };
    let mut expanded: Vec<(usize, usize, u64)> = Vec::new();
    match method {
        Method::Mehlhorn => {
            let tree = search(&g, &terms, true, false, None, None);
            // The terminal whose region holds each reached node, where its predecessor chain
            // starts: every chain is walked once, then its nodes are resolved.
            let mut base = vec![NONE as usize; n];
            let mut chain = Vec::new();
            for v in 0..n {
                if tree.dist[v] == INF {
                    continue;
                }
                let mut x = v;
                while base[x] == NONE as usize && tree.pred[x] != NONE {
                    chain.push(x);
                    x = tree.pred[x] as usize;
                }
                let root = if base[x] == NONE as usize { x } else { base[x] };
                base[x] = root;
                for y in chain.drain(..) {
                    base[y] = root;
                }
            }
            // Bridges share the chains near their terminals: a walk stops at a node whose
            // chain is already in, so each tree edge is taken once.
            let mut walked = vec![false; n];
            let mut walk = |mut v: usize, out: &mut Vec<(usize, usize, u64)>| {
                while tree.pred[v] != NONE && !walked[v] {
                    walked[v] = true;
                    let p = tree.pred[v] as usize;
                    out.push((p.min(v), p.max(v), g.weight(p, v).unwrap_or(0)));
                    v = p;
                }
            };
            // Cheapest bridge edge between the regions of every pair of terminals.
            let mut bridges: std::collections::BTreeMap<(usize, usize), (u128, usize, usize)> =
                Default::default();
            for (u, v, w) in g.edge_list() {
                g.tick();
                let (a, b) = (base[u], base[v]);
                if a == NONE as usize || b == NONE as usize || a == b {
                    continue;
                }
                let cost = tree.dist[u] + u128::from(w) + tree.dist[v];
                let key = (a.min(b), a.max(b));
                let entry = bridges.entry(key).or_insert((cost, u, v));
                if cost < entry.0 {
                    *entry = (cost, u, v);
                }
            }
            // ((component a, component b), (cost, u, v)) by increasing cost.
            let mut order: Vec<_> = bridges.into_iter().collect();
            order.sort_by_key(|&(k, (c, _, _)): &((usize, usize), (u128, usize, usize))| (c, k));
            let mut dsu = Dsu::new(n);
            let mut joined = 0;
            for ((a, b), (_, u, v)) in order {
                if dsu.union(a, b) {
                    joined += 1;
                    expanded.push((u.min(v), u.max(v), g.weight(u, v).unwrap_or(0)));
                    walk(u, &mut expanded);
                    walk(v, &mut expanded);
                }
            }
            if joined + 1 != terms.len() {
                return Err(Error::NotConnected(
                    "the terminals are not in one connected component".into(),
                ));
            }
        }
        Method::Kou => {
            let trees: Vec<super::search::Tree> = terms
                .iter()
                .map(|&t| search(&g, &[t], true, false, None, None))
                .collect();
            let mut closure: Vec<(u128, usize, usize)> = Vec::new();
            for i in 0..terms.len() {
                g.tick_by(1 + terms.len() / 32);
                for j in i + 1..terms.len() {
                    let d = trees[i].dist[terms[j]];
                    if d != INF {
                        closure.push((d, i, j));
                    }
                }
            }
            cancel::sort(&mut closure);
            let mut dsu = Dsu::new(terms.len());
            let mut joined = 0;
            for (_, i, j) in closure {
                if dsu.union(i, j) {
                    joined += 1;
                    path_edges(&trees[i], terms[j], &mut expanded);
                }
            }
            if joined + 1 != terms.len() {
                return Err(Error::NotConnected(
                    "the terminals are not in one connected component".into(),
                ));
            }
        }
    }
    expanded.sort_unstable();
    expanded.dedup();
    let mut by_weight = expanded;
    by_weight.sort_by_key(|&(u, v, w)| (w, u, v));
    let mst = kruskal(n, by_weight);
    let mut pruned = prune(n, mst, &is_term);
    pruned.sort_unstable();
    Ok(to_weighted(&g, pruned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigint::BigInt;
    use crate::graph::Graph;

    fn snapshot(directed: bool, nodes: &[&str], edges: &[(&str, &str, u64)]) -> Snapshot {
        let mut g = Graph::new(directed);
        g.add_nodes(nodes.iter().copied()).unwrap();
        g.add_edges(edges.iter().copied()).unwrap();
        g.commit("test")
    }

    fn complete(n: usize, extra: &[&str]) -> Snapshot {
        let names: Vec<String> = (0..n).map(|i| format!("{i:02}")).collect();
        let mut nodes: Vec<&str> = names.iter().map(String::as_str).collect();
        nodes.extend_from_slice(extra);
        let mut edges = Vec::new();
        for i in 0..n {
            for j in i + 1..n {
                edges.push((nodes[i], nodes[j], 1));
            }
        }
        snapshot(false, &nodes, &edges)
    }

    #[test]
    fn spanning_tree_counts_are_exact() {
        // One tree whose weight product is 2**54, whichever row is dropped.
        let path = snapshot(
            false,
            &["a", "b", "c"],
            &[("a", "b", 1), ("b", "c", 1 << 54)],
        );
        for root in ["a", "b", "c"] {
            assert_eq!(
                number_of_spanning_trees(&path, Some(root), true).unwrap(),
                2f64.powi(54)
            );
            assert_eq!(
                number_of_spanning_trees(&path, Some(root), false).unwrap(),
                1.0
            );
        }
        // An isolated node leaves no spanning tree, in either ID order.
        for extra in ["!", "~"] {
            let g = complete(24, &[extra]);
            assert_eq!(number_of_spanning_trees(&g, None, false).unwrap(), 0.0);
            assert_eq!(
                number_of_spanning_trees(&g, Some(extra), true).unwrap(),
                0.0
            );
        }
        // Cayley's formula, rounded once.
        for n in 2..=40usize {
            let got = number_of_spanning_trees(&complete(n, &[]), None, false).unwrap();
            let want = (2..n).fold(BigInt::one(), |x, _| &x * &BigInt::from(n));
            assert_eq!(got, want.to_f64(), "{n}");
        }
        // One tree with the largest weights: an elimination in floats once gave 2,048 times the
        // count for the root "0".
        let tree = snapshot(
            false,
            &["0", "1", "2", "3"],
            &[("0", "1", 1), ("1", "2", 1 << 63), ("1", "3", u64::MAX)],
        );
        for root in ["0", "1", "2", "3"] {
            let want = (1u128 << 63) * u128::from(u64::MAX);
            let got = number_of_spanning_trees(&tree, Some(root), true).unwrap();
            assert_eq!(got, want as f64);
        }
        // The product of 17 such weights is beyond the f64 range.
        let names: Vec<String> = (0..18).map(|i| format!("{i:02}")).collect();
        let edges: Vec<(&str, &str, u64)> = names
            .windows(2)
            .map(|w| (w[0].as_str(), w[1].as_str(), u64::MAX))
            .collect();
        let nodes: Vec<&str> = names.iter().map(String::as_str).collect();
        assert_eq!(
            number_of_spanning_trees(&snapshot(false, &nodes, &edges), None, true),
            Err(Error::Overflow("spanning tree count"))
        );
        // Weight-0 edges carry no weighted tree.
        let zero = snapshot(false, &["a", "b"], &[("a", "b", 0)]);
        assert_eq!(number_of_spanning_trees(&zero, None, true).unwrap(), 0.0);
        assert_eq!(number_of_spanning_trees(&zero, None, false).unwrap(), 1.0);
        // Directed: arborescences point away from the root.
        let arcs = snapshot(
            true,
            &["a", "b", "c"],
            &[("a", "b", 2), ("b", "c", 3), ("c", "b", 1)],
        );
        assert_eq!(
            number_of_spanning_trees(&arcs, Some("a"), true).unwrap(),
            6.0
        );
        assert_eq!(
            number_of_spanning_trees(&arcs, Some("b"), true).unwrap(),
            0.0
        );
        assert_eq!(
            number_of_spanning_trees(&arcs, Some("c"), false).unwrap(),
            0.0
        );
    }

    #[test]
    fn steiner_methods_are_checked_for_any_terminals() {
        let s = snapshot(
            false,
            &["a", "b", "c"],
            &[("a", "b", 1), ("b", "c", 1 << 54)],
        );
        let terminals: [&[&str]; 4] = [&[], &["a"], &["a", "a"], &["a", "c"]];
        for terms in terminals {
            assert!(matches!(
                steiner_tree(&s, terms, Some("bad")),
                Err(Error::InvalidArgument(_))
            ));
            for method in [None, Some("mehlhorn"), Some("kou")] {
                let tree = steiner_tree(&s, terms, method).unwrap();
                assert_eq!(
                    tree.len(),
                    if terms.len() == 2 && terms[0] != terms[1] {
                        2
                    } else {
                        0
                    }
                );
            }
        }
    }

    #[test]
    fn mehlhorn_regions_and_bridge_paths_take_linear_work() {
        // Terminals at both ends of a long path: rebuilding every node's chain to find its
        // region took quadratic work.
        let n = 100_001;
        let names: Vec<String> = (0..n).map(|i| format!("{i:06}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let edges: Vec<(&str, &str, u64)> = refs.windows(2).map(|w| (w[0], w[1], 1)).collect();
        let s = snapshot(false, &refs, &edges);
        let tree = steiner_tree(&s, &[refs[0], refs[n - 1]], None).unwrap();
        assert_eq!(tree.len(), n - 1);
        // Terminals one heavy edge from the end of a chain out of `t`: every bridge's path
        // shares the chain.
        let k = 2_000;
        let chain: Vec<String> = (0..k).map(|i| format!("c{i:04}")).collect();
        let leaves: Vec<String> = (0..k).map(|i| format!("x{i:04}")).collect();
        let mut nodes: Vec<&str> = vec!["t"];
        nodes.extend(chain.iter().map(String::as_str));
        nodes.extend(leaves.iter().map(String::as_str));
        let mut edges: Vec<(&str, &str, u64)> =
            nodes[..=k].windows(2).map(|w| (w[0], w[1], 1)).collect();
        let hub = chain[k - 1].as_str();
        edges.extend(leaves.iter().map(|x| (hub, x.as_str(), k as u64 + 1)));
        let s = snapshot(false, &nodes, &edges);
        let mut terminals = vec!["t"];
        terminals.extend(leaves.iter().map(String::as_str));
        let tree = steiner_tree(&s, &terminals, None).unwrap();
        assert_eq!(tree.len(), 2 * k);
        let weight: u64 = tree.iter().map(|e| e.2).sum();
        assert_eq!(weight, k as u64 + k as u64 * (k as u64 + 1));
    }
}
