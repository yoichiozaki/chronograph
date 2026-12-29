//! Chordal graphs and tree decompositions: chordality testing by maximum cardinality search,
//! the maximal cliques and treewidth of chordal graphs, minimal triangulation (MCS-M), and
//! tree decompositions by the minimum-degree and minimum-fill-in heuristics or exactly.
//!
//! Undirected graphs only; self-loops are ignored throughout.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap};
use std::sync::Arc;

use super::frozen::Frozen;
use super::{NodeMap, Nodes, new_snapshot, require_undirected, to_groups, to_ids, to_map};
use crate::cancel::{Large, Ticker, poll_by};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// A tree decomposition: its width, its bags (sorted node lists) and its tree edges as pairs of
/// bag indexes.
pub type TreeDecomposition = (i64, Vec<Nodes>, Vec<(usize, usize)>);

/// Simple neighbor lists (no self-loops), ascending.
fn simple(g: &Frozen) -> Vec<Vec<usize>> {
    (0..g.n())
        .map(|v| {
            g.out(v)
                .iter()
                .map(|&u| u as usize)
                .filter(|&u| u != v)
                .collect()
        })
        .collect()
}

fn adjacent(adj: &[Vec<usize>], u: usize, v: usize) -> bool {
    adj[u].binary_search(&v).is_ok()
}

/// Maximum cardinality search: the visit order (each next node has the most visited
/// neighbors, ties to the smallest index).
fn mcs(adj: &[Vec<usize>]) -> Vec<usize> {
    let ticker = Ticker::new();
    let n = adj.len();
    let mut label = vec![0usize; n];
    let mut done = vec![false; n];
    let mut heap: BinaryHeap<(usize, Reverse<usize>)> = (0..n).map(|v| (0, Reverse(v))).collect();
    let mut order = Vec::with_capacity(n);
    while let Some((l, Reverse(v))) = heap.pop() {
        ticker.tick();
        if done[v] || l != label[v] {
            continue;
        }
        done[v] = true;
        order.push(v);
        for &u in &adj[v] {
            if !done[u] {
                label[u] += 1;
                heap.push((label[u], Reverse(u)));
            }
        }
    }
    order
}

/// For an MCS order: every node's earlier neighbors, and whether each such set is a clique
/// (Tarjan and Yannakakis: it suffices that the earlier neighbors other than the latest one
/// are adjacent to the latest one).
fn earlier_sets(adj: &[Vec<usize>], order: &[usize]) -> (Vec<Vec<usize>>, Vec<usize>, bool) {
    let ticker = Ticker::new();
    let n = adj.len();
    let mut position = vec![0usize; n];
    for (i, &v) in order.iter().enumerate() {
        position[v] = i;
    }
    let mut chordal = true;
    let mut earlier = vec![Vec::new(); n];
    let mut parent = vec![usize::MAX; n];
    for &v in order {
        ticker.tick();
        let before: Vec<usize> = adj[v]
            .iter()
            .copied()
            .filter(|&u| position[u] < position[v])
            .collect();
        if let Some(&p) = before.iter().max_by_key(|&&u| position[u]) {
            parent[v] = p;
            if before.iter().any(|&u| u != p && !adjacent(adj, u, p)) {
                chordal = false;
            }
        }
        earlier[v] = before;
    }
    (earlier, parent, chordal)
}

/// Whether the graph is chordal (every cycle of four or more nodes has a chord), by maximum
/// cardinality search in `O(n + m log n)`. Self-loops are ignored.
pub fn is_chordal(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let adj = simple(&g);
    Ok(earlier_sets(&adj, &mcs(&adj)).2)
}

/// The maximal cliques of a chordal graph, sorted. `InvalidArgument` if the graph is not
/// chordal.
pub fn chordal_graph_cliques(snapshot: &Snapshot) -> Result<Vec<Nodes>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let adj = simple(&g);
    let order = mcs(&adj);
    let (earlier, parent, chordal) = earlier_sets(&adj, &order);
    if !chordal {
        return Err(Error::InvalidArgument("the graph is not chordal".into()));
    }
    // C(v) = {v} + earlier(v) is not maximal iff some w has parent v and earlier(w) = C(v).
    let mut maximal = vec![true; g.n()];
    for w in 0..g.n() {
        let p = parent[w];
        if p != usize::MAX && earlier[w].len() == earlier[p].len() + 1 {
            maximal[p] = false;
        }
    }
    let cliques: Vec<Vec<usize>> = (0..g.n())
        .filter(|&v| maximal[v])
        .map(|v| {
            let mut c = earlier[v].clone();
            c.push(v);
            c
        })
        .collect();
    Ok(to_groups(&g, cliques))
}

/// Treewidth of a chordal graph: the size of its largest clique minus one (-1 without nodes).
/// `InvalidArgument` if the graph is not chordal.
pub fn chordal_graph_treewidth(snapshot: &Snapshot) -> Result<i64> {
    let cliques = chordal_graph_cliques(snapshot)?;
    Ok(cliques.iter().map(|c| c.len() as i64).max().unwrap_or(0) - 1)
}

/// A minimal triangulation by MCS-M (Berry, Blair, Heggernes and Peyton), as NetworkX's
/// `complete_to_chordal_graph`: the chordal graph made of the input and the added chords (as
/// a new snapshot), and the elimination ordering `{node: number}` (numbers `n` down to 1 in
/// visit order, ties by smallest ID). Unlike NetworkX, which returns zeros for an already
/// chordal input, the ordering is always the MCS-M ordering (then a perfect elimination
/// ordering).
pub fn complete_to_chordal_graph(snapshot: &Snapshot) -> Result<(Snapshot, NodeMap<usize>)> {
    let ticker = Ticker::new();
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let adj = simple(&g);
    let n = g.n();
    let mut weight = vec![0usize; n];
    let mut numbered = vec![false; n];
    let mut alpha = vec![0usize; n];
    let mut chords: BTreeSet<(usize, usize)> = BTreeSet::new();
    // Minimax search: cost[x] = smallest possible largest weight of an internal node on a path
    // from z to x through unnumbered nodes (-1 for a neighbor of z).
    let mut cost = vec![i64::MAX; n];
    for i in (1..=n).rev() {
        ticker.tick_by(n / 16);
        let z = (0..n)
            .filter(|&v| !numbered[v])
            .max_by(|&a, &b| weight[a].cmp(&weight[b]).then(b.cmp(&a)))
            .expect("an unnumbered node remains");
        numbered[z] = true;
        alpha[z] = i;
        cost.iter_mut().for_each(|c| *c = i64::MAX);
        let mut heap: BinaryHeap<Reverse<(i64, usize)>> = BinaryHeap::new();
        for &x in &adj[z] {
            if !numbered[x] {
                cost[x] = -1;
                heap.push(Reverse((-1, x)));
            }
        }
        while let Some(Reverse((c, u))) = heap.pop() {
            ticker.tick();
            if c != cost[u] {
                continue;
            }
            let through = c.max(weight[u] as i64);
            for &x in &adj[u] {
                if !numbered[x] && through < cost[x] {
                    cost[x] = through;
                    heap.push(Reverse((through, x)));
                }
            }
        }
        let mut update = Vec::new();
        for y in 0..n {
            if numbered[y] {
                continue;
            }
            if adjacent(&adj, y, z) {
                update.push(y);
            } else if cost[y] < weight[y] as i64 {
                update.push(y);
                chords.insert((z.min(y), z.max(y)));
            }
        }
        for y in update {
            weight[y] += 1;
        }
    }
    let mut edges: Vec<(Arc<str>, Arc<str>, u64)> = g
        .edge_list()
        .into_iter()
        .map(|(u, v, w)| (g.id(u), g.id(v), w))
        .collect();
    edges.extend(chords.into_iter().map(|(u, v)| (g.id(u), g.id(v), 1)));
    let h = new_snapshot(false, &g.ids, &edges, "chordal completion")?;
    Ok((h, to_map(&g, alpha.into_iter().enumerate())))
}

/// Eliminates nodes chosen by `pick(graph, alive, remaining)` (which returns `None` once the
/// remaining graph should become the first bag) and builds the tree decomposition as
/// NetworkX's `treewidth_decomp`.
fn decompose(
    g: &Frozen,
    mut pick: impl FnMut(&[BTreeSet<usize>], &[bool], usize) -> Option<usize>,
) -> TreeDecomposition {
    let ticker = Ticker::new();
    let n = g.n();
    let sets = simple(g).into_iter().map(|l| l.into_iter().collect());
    let mut graph: Large<Vec<BTreeSet<usize>>> = Large::new(sets.collect());
    let mut alive = vec![true; n];
    let mut left = n;
    let mut stack: Vec<(usize, BTreeSet<usize>)> = Vec::new();
    while let Some(x) = pick(&graph, &alive, left) {
        let nbrs = std::mem::take(&mut graph[x]);
        for &u in &nbrs {
            ticker.tick_by(1 + nbrs.len());
            for &v in &nbrs {
                if u != v {
                    graph[u].insert(v);
                }
            }
            graph[u].remove(&x);
        }
        alive[x] = false;
        left -= 1;
        stack.push((x, nbrs));
    }
    let first: BTreeSet<usize> = (0..n).filter(|&v| alive[v]).collect();
    let mut width = first.len() as i64 - 1;
    let mut bags = vec![first];
    let mut edges = Vec::new();
    while let Some((x, mut nbrs)) = stack.pop() {
        let holds = |bag: &BTreeSet<usize>| {
            ticker.tick();
            nbrs.is_subset(bag)
        };
        let old = bags.iter().position(holds).unwrap_or(0);
        nbrs.insert(x);
        width = width.max(nbrs.len() as i64 - 1);
        bags.push(nbrs);
        edges.push((old, bags.len() - 1));
    }
    let bags = bags.into_iter().map(|b| to_ids(g, b)).collect();
    (width, bags, edges)
}

/// Tree decomposition by the minimum-degree heuristic (NetworkX's `treewidth_min_degree`):
/// repeatedly eliminate a node of smallest degree (ties to the node queued first; the
/// neighbors of an eliminated node are re-queued in ID order, where NetworkX's order depends on
/// set iteration) until the remaining nodes form a clique. Returns the width (an upper bound of
/// the treewidth; -1 without nodes), the bags and the tree edges.
pub fn treewidth_min_degree(snapshot: &Snapshot) -> Result<TreeDecomposition> {
    let ticker = Ticker::new();
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let mut count = 0u64;
    let mut heap: BinaryHeap<Reverse<(usize, u64, usize)>> = BinaryHeap::new();
    for v in 0..g.n() {
        let d = g.out(v).iter().filter(|&&u| u as usize != v).count();
        heap.push(Reverse((d, count, v)));
        count += 1;
    }
    let mut update: Vec<usize> = Vec::new();
    Ok(decompose(&g, |graph, alive, left| {
        for &u in &update {
            heap.push(Reverse((graph[u].len(), count, u)));
            count += 1;
        }
        update.clear();
        while let Some(Reverse((d, _, v))) = heap.pop() {
            ticker.tick();
            if !alive[v] || graph[v].len() != d {
                continue;
            }
            if d + 1 == left {
                return None;
            }
            update.extend(graph[v].iter().copied());
            return Some(v);
        }
        None
    }))
}

/// Tree decomposition by the minimum-fill-in heuristic, identical to NetworkX's
/// `treewidth_min_fill_in`: repeatedly eliminate the node whose neighbors miss the fewest
/// edges among themselves (scanning nodes by increasing degree, ties in ID order) until the
/// remaining nodes form a clique.
pub fn treewidth_min_fill_in(snapshot: &Snapshot) -> Result<TreeDecomposition> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(decompose(&g, |graph, alive, _| {
        poll_by(alive.len() / 16);
        let mut nodes: Vec<usize> = (0..alive.len()).filter(|&v| alive[v]).collect();
        if nodes.is_empty() {
            return None;
        }
        nodes.sort_by_key(|&v| graph[v].len());
        if graph[nodes[0]].len() + 1 == nodes.len() {
            return None;
        }
        let mut best: Option<(usize, usize)> = None;
        for &v in &nodes {
            // Twice the number of missing edges among v's neighbors.
            let doubled: usize = graph[v]
                .iter()
                .map(|&u| {
                    poll_by(1 + graph[v].len() / 2);
                    graph[v]
                        .iter()
                        .filter(|&&w| w != u && !graph[u].contains(&w))
                        .count()
                })
                .sum();
            if doubled == 0 {
                return Some(v);
            }
            if best.is_none_or(|(b, _)| doubled < b) {
                best = Some((doubled, v));
            }
        }
        best.map(|(_, v)| v)
    }))
}

#[cfg(test)]
thread_local! {
    /// Slots that [`treewidth_exact`] initialized and nodes and bags that it looked at to build the
    /// decomposition.
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
fn count_steps(_steps: usize) {
    #[cfg(test)]
    STEPS.with(|c| c.set(c.get() + _steps));
}

/// The positions of the set bits, ascending.
fn ones(mut bits: u32) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        let i = (bits != 0).then(|| bits.trailing_zeros() as usize)?;
        bits &= bits - 1;
        Some(i)
    })
}

/// Exact treewidth by dynamic programming over node subsets (Bodlaender et al.), component by
/// component, returned with an optimal tree decomposition: those of the components, each joined
/// to the first bag by its own first bag. `InvalidArgument` if a connected
/// component has more than 20 nodes (time and memory grow as `2^k`).
pub fn treewidth_exact(snapshot: &Snapshot) -> Result<TreeDecomposition> {
    let ticker = Ticker::new();
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let adj = simple(&g);
    let comps = super::components::weak_components(&g);
    // Indexes within the own component; neighbors never lie in another one.
    let mut local = vec![0usize; g.n()];
    count_steps(local.len());
    let mut width = -1;
    let mut bags: Vec<Nodes> = Vec::new();
    let mut edges = Vec::new();
    for comp in &comps {
        let k = comp.len();
        if k > 20 {
            return Err(Error::InvalidArgument(format!(
                "exact treewidth supports components of at most 20 nodes, got {k}"
            )));
        }
        for (i, &v) in comp.iter().enumerate() {
            local[v] = i;
        }
        let mut nb: Vec<u32> = comp
            .iter()
            .map(|&v| adj[v].iter().fold(0u32, |m, &u| m | (1 << local[u])))
            .collect();
        // q(s, v): neighbors outside s + {v} of v's component in G[s + {v}].
        let q = |s: u32, v: usize| -> u32 {
            let allowed = s | (1 << v);
            let mut comp_bits = 1u32 << v;
            let mut frontier = comp_bits;
            while frontier != 0 {
                let mut next = 0;
                let mut f = frontier;
                while f != 0 {
                    let x = f.trailing_zeros() as usize;
                    f &= f - 1;
                    next |= nb[x];
                }
                let grow = next & allowed & !comp_bits;
                comp_bits |= grow;
                frontier = grow;
            }
            let mut out = 0;
            let mut c = comp_bits;
            while c != 0 {
                let x = c.trailing_zeros() as usize;
                c &= c - 1;
                out |= nb[x];
            }
            out & !allowed
        };
        let full = if k == 32 { u32::MAX } else { (1u32 << k) - 1 };
        let mut tw = vec![u8::MAX; 1usize << k];
        let mut choice = vec![0u8; 1usize << k];
        tw[0] = 0;
        for s in 1..=full {
            let mut bits = s;
            while bits != 0 {
                ticker.tick();
                let v = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let rest = s & !(1 << v);
                let value = tw[rest as usize].max(q(rest, v).count_ones() as u8);
                if value < tw[s as usize] {
                    tw[s as usize] = value;
                    choice[s as usize] = v as u8;
                }
            }
        }
        // Elimination order: the last node eliminated is choice[full], and so on backwards.
        let mut s = full;
        let mut rev = Vec::with_capacity(k);
        while s != 0 {
            let v = choice[s as usize] as usize;
            rev.push(v);
            s &= !(1 << v);
        }
        // As `decompose`: eliminate in that order until the rest is a clique, the first bag.
        let mut alive = full;
        let mut stack = Vec::with_capacity(k);
        while let Some(v) = rev.pop() {
            count_steps(k);
            if ones(alive).all(|x| nb[x] | (1 << x) == alive) {
                break;
            }
            let nbrs = nb[v];
            for u in ones(nbrs) {
                nb[u] = (nb[u] | nbrs) & !(1 << u) & !(1 << v);
            }
            alive &= !(1 << v);
            stack.push((v, nbrs));
        }
        let base = bags.len();
        let mut own = vec![alive];
        if base > 0 {
            edges.push((0, base));
        }
        while let Some((v, nbrs)) = stack.pop() {
            let holds = |&bag: &u32| {
                count_steps(1);
                nbrs & !bag == 0
            };
            let old = own.iter().position(holds).unwrap_or(0);
            edges.push((base + old, base + own.len()));
            own.push(nbrs | (1 << v));
        }
        for bag in own {
            width = width.max(i64::from(bag.count_ones()) - 1);
            bags.push(to_ids(&g, ones(bag).map(|i| comp[i])));
        }
    }
    if bags.is_empty() {
        bags.push(Vec::new());
    }
    Ok((width, bags, edges))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Graph;

    #[test]
    fn exact_treewidth_is_linear_in_the_number_of_components() {
        for count in [10, 100, 1000] {
            let names: Vec<String> = (0..3 * count).map(|i| format!("{i:04}")).collect();
            let mut g = Graph::undirected();
            g.add_nodes(names.iter().map(String::as_str)).unwrap();
            for path in names.chunks(3) {
                g.add_edge(&path[0], &path[1], 1).unwrap();
                g.add_edge(&path[1], &path[2], 1).unwrap();
            }
            STEPS.with(|c| c.set(0));
            let (width, bags, edges) = treewidth_exact(&g.commit("paths")).unwrap();
            assert_eq!(
                (width, bags.len(), edges.len()),
                (1, 2 * count, 2 * count - 1)
            );
            // Three slots, two looks at three nodes and one bag for each path.
            assert_eq!(STEPS.with(|c| c.get()), 10 * count);
        }
    }
}
