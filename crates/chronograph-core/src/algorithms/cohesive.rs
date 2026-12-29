//! Cohesive subgraphs: core numbers (Batagelj–Zaversnik), k-cores, shells, crusts and coronas,
//! onion layers, truss decomposition (Wang–Cheng) and densest subgraphs (Charikar's peeling
//! and Greedy++).
//!
//! Core-based functions reject graphs with self-loops, as NetworkX does. For directed graphs a
//! node's degree is its in-degree plus its out-degree.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::cliques::simple_adj;
use super::frozen::Frozen;
use super::{Edge, EdgeMap, NodeMap, TotalF64, require_undirected, to_edge, to_ids, to_map};
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

fn reject_self_loops(g: &Frozen) -> Result<()> {
    if (0..g.n()).any(|v| g.has_self_loop(v)) {
        Err(Error::InvalidArgument(
            "the graph has self-loops, which this decomposition does not allow".into(),
        ))
    } else {
        Ok(())
    }
}

/// Neighbor multiset used by the core decomposition: incident nodes, or predecessors followed
/// by successors if directed (a reciprocated pair appears twice).
fn core_neighbors(g: &Frozen) -> Vec<Vec<usize>> {
    (0..g.n())
        .map(|v| {
            let ins: &[u32] = if g.directed { g.inc(v) } else { &[] };
            ins.iter().chain(g.out(v)).map(|&u| u as usize).collect()
        })
        .collect()
}

/// Core numbers by bucket peeling, `O(n + m)`.
fn cores(adj: &[Vec<usize>]) -> Vec<usize> {
    let n = adj.len();
    let mut deg: Vec<usize> = adj.iter().map(Vec::len).collect();
    let maxd = deg.iter().copied().max().unwrap_or(0);
    // Nodes sorted by degree with bucket starts (Batagelj–Zaversnik).
    let mut bin = vec![0usize; maxd + 2];
    for &d in &deg {
        bin[d] += 1;
    }
    let mut start = 0;
    for b in bin.iter_mut() {
        let c = *b;
        *b = start;
        start += c;
    }
    let mut pos = vec![0usize; n];
    let mut vert = vec![0usize; n];
    for v in 0..n {
        pos[v] = bin[deg[v]];
        vert[pos[v]] = v;
        bin[deg[v]] += 1;
    }
    for d in (1..=maxd + 1).rev() {
        bin[d] = bin[d - 1];
    }
    bin[0] = 0;
    let ticker = Ticker::new();
    for i in 0..n {
        ticker.tick();
        let v = vert[i];
        for &u in &adj[v] {
            if deg[u] > deg[v] {
                let du = deg[u];
                let pu = pos[u];
                let pw = bin[du];
                let w = vert[pw];
                if u != w {
                    pos[u] = pw;
                    vert[pu] = w;
                    pos[w] = pu;
                    vert[pw] = u;
                }
                bin[du] += 1;
                deg[u] -= 1;
            }
        }
    }
    deg
}

/// Core number of every node: the largest `k` such that the node belongs to a subgraph whose
/// nodes all have degree at least `k`. `InvalidArgument` if the graph has self-loops.
pub fn core_number(snapshot: &Snapshot) -> Result<NodeMap<usize>> {
    let g = snapshot.frozen();
    reject_self_loops(&g)?;
    Ok(to_map(
        &g,
        cores(&core_neighbors(&g)).into_iter().enumerate(),
    ))
}

fn core_select(
    snapshot: &Snapshot,
    k: Option<usize>,
    keep: impl Fn(&Frozen, &[usize], usize, usize) -> bool,
) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    reject_self_loops(&g)?;
    let adj = core_neighbors(&g);
    let core = cores(&adj);
    let k = k.unwrap_or_else(|| core.iter().copied().max().unwrap_or(0));
    Ok(to_ids(&g, (0..g.n()).filter(|&v| keep(&g, &core, k, v))))
}

/// Nodes of the k-core: the maximal subgraph with minimum degree `k` (default: the largest
/// core number). Sorted.
pub fn k_core(snapshot: &Snapshot, k: Option<usize>) -> Result<Vec<Arc<str>>> {
    core_select(snapshot, k, |_, core, k, v| core[v] >= k)
}

/// Nodes of the k-shell: core number exactly `k` (default: the largest). Sorted.
pub fn k_shell(snapshot: &Snapshot, k: Option<usize>) -> Result<Vec<Arc<str>>> {
    core_select(snapshot, k, |_, core, k, v| core[v] == k)
}

/// Nodes of the k-crust: core number at most `k` (default: the largest minus one). Sorted.
pub fn k_crust(snapshot: &Snapshot, k: Option<usize>) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    reject_self_loops(&g)?;
    let core = cores(&core_neighbors(&g));
    let k = match k {
        Some(k) => k,
        None => match core.iter().copied().max() {
            Some(m) if m > 0 => m - 1,
            Some(_) => return Ok(Vec::new()),
            None => 0,
        },
    };
    Ok(to_ids(&g, (0..g.n()).filter(|&v| core[v] <= k)))
}

/// Nodes of the k-corona: nodes of the k-core with exactly `k` neighbors in it (default `k`: the
/// largest core number). Sorted.
pub fn k_corona(snapshot: &Snapshot, k: Option<usize>) -> Result<Vec<Arc<str>>> {
    core_select(snapshot, k, |g, core, k, v| {
        let ins: &[u32] = if g.directed { g.inc(v) } else { &[] };
        core[v] >= k
            && ins
                .iter()
                .chain(g.out(v))
                .filter(|&&u| core[u as usize] >= k)
                .count()
                == k
    })
}

/// Onion decomposition (Hébert-Dufresne et al.): the layer of every node, peeling all nodes of
/// minimum remaining degree at once. Undirected graphs without self-loops. `O(n + m)`: the
/// nodes of each layer come from degree buckets (a layer either takes the nodes whose degree
/// just fell to the current core or opens the next nonempty bucket), never from a scan of
/// every node.
pub fn onion_layers(snapshot: &Snapshot) -> Result<NodeMap<usize>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    reject_self_loops(&g)?;
    let n = g.n();
    let adj = simple_adj(&g);
    let mut deg: Vec<usize> = adj.iter().map(Vec::len).collect();
    let mut layer = vec![0usize; n];
    let mut alive = vec![true; n];
    let mut current_core = 0;
    let mut current_layer = 1;
    // Isolated nodes form the first layer, as in NetworkX.
    let mut isolated = false;
    for v in 0..n {
        if deg[v] == 0 {
            layer[v] = current_layer;
            alive[v] = false;
            isolated = true;
        }
    }
    if isolated {
        current_layer += 1;
    }
    // bucket[d]: nodes that had degree d when pushed (stale entries are skipped); every alive
    // node has an entry for its current degree unless it is pending.
    let maxd = deg.iter().copied().max().unwrap_or(0);
    let mut bucket: Vec<Vec<usize>> = vec![Vec::new(); maxd + 1];
    for v in 0..n {
        if alive[v] {
            bucket[deg[v]].push(v);
        }
    }
    // Alive nodes whose degree fell to the current core or below: the next layer, if any.
    let mut pending: Vec<usize> = Vec::new();
    let mut d = 0;
    loop {
        let this = if pending.is_empty() {
            // Every alive node has a degree above the current core: the layer is the
            // nonempty bucket of smallest degree, which becomes the core.
            let mut found = Vec::new();
            while d <= maxd && found.is_empty() {
                found = std::mem::take(&mut bucket[d])
                    .into_iter()
                    .filter(|&v| alive[v] && deg[v] == d)
                    .collect();
                if found.is_empty() {
                    d += 1;
                }
            }
            if found.is_empty() {
                break;
            }
            current_core = current_core.max(d);
            found
        } else {
            std::mem::take(&mut pending)
        };
        for &v in &this {
            layer[v] = current_layer;
            alive[v] = false;
        }
        for &v in &this {
            g.tick();
            for &u in &adj[v] {
                if alive[u] {
                    deg[u] -= 1;
                    if deg[u] == current_core {
                        pending.push(u);
                    } else if deg[u] > current_core {
                        bucket[deg[u]].push(u);
                    }
                }
            }
        }
        current_layer += 1;
    }
    Ok(to_map(&g, layer.into_iter().enumerate()))
}

/// Edge ids of a simple undirected graph and, per node, (neighbor, edge id) sorted by neighbor.
/// Edge endpoints by edge id, and per node its (neighbor, edge id) pairs.
type EdgeIndex = (Vec<(usize, usize)>, Vec<Vec<(usize, usize)>>);

fn edge_index(adj: &[Vec<usize>]) -> EdgeIndex {
    let mut edges = Vec::new();
    let mut inc: Vec<Vec<(usize, usize)>> = vec![Vec::new(); adj.len()];
    let ticker = Ticker::new();
    for (u, list) in adj.iter().enumerate() {
        ticker.tick();
        for &v in list {
            if u < v {
                let id = edges.len();
                edges.push((u, v));
                inc[u].push((v, id));
                inc[v].push((u, id));
            }
        }
    }
    for list in &mut inc {
        list.sort_unstable();
    }
    (edges, inc)
}

/// Trussness of every edge: the largest `k` such that the edge belongs to the k-truss (every
/// edge of the subgraph lies in at least `k - 2` of its triangles). Edges in no triangle have
/// trussness 2. Undirected graphs without self-loops. The triangles through an edge are found
/// by probing the smaller endpoint row in the larger one (binary search), and an edge whose
/// remaining support is 0 is peeled without looking for triangles, so a star costs
/// `O(m log m)` rather than `O(m^2)`; `O(m^{1.5} log m)` in general.
pub fn truss_numbers(snapshot: &Snapshot) -> Result<EdgeMap<usize>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    reject_self_loops(&g)?;
    let adj = simple_adj(&g);
    let (edges, inc) = edge_index(&adj);
    let m = edges.len();
    let common = |a: usize, b: usize, alive: &[bool]| -> Vec<(usize, usize)> {
        // Triangles through edge (a, b): third node w with both edges alive, as edge ids
        // (the edge from a, then the edge from b).
        let (short, long, swapped) = if inc[a].len() <= inc[b].len() {
            (&inc[a], &inc[b], false)
        } else {
            (&inc[b], &inc[a], true)
        };
        g.tick_by(1 + short.len() / 8);
        let mut out = Vec::new();
        for &(w, e1) in short {
            if let Ok(i) = long.binary_search_by_key(&w, |&(x, _)| x) {
                let e2 = long[i].1;
                if alive[e1] && alive[e2] {
                    out.push(if swapped { (e2, e1) } else { (e1, e2) });
                }
            }
        }
        out
    };
    let all = vec![true; m];
    let mut support: Vec<usize> = edges
        .iter()
        .map(|&(a, b)| common(a, b, &all).len())
        .collect();
    let mut alive = vec![true; m];
    let mut truss = vec![2usize; m];
    // Peel edges in order of support with a lazy min-heap.
    let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<(usize, usize)>> =
        (0..m).map(|e| std::cmp::Reverse((support[e], e))).collect();
    let mut k = 2;
    while let Some(std::cmp::Reverse((s, e))) = heap.pop() {
        g.tick();
        if !alive[e] || s != support[e] {
            continue;
        }
        k = k.max(s + 2);
        truss[e] = k;
        alive[e] = false;
        if s == 0 {
            continue;
        }
        let (a, b) = edges[e];
        for (e1, e2) in common(a, b, &alive) {
            for f in [e1, e2] {
                if support[f] > 0 {
                    support[f] -= 1;
                    heap.push(std::cmp::Reverse((support[f], f)));
                }
            }
        }
    }
    let mut out = EdgeMap::new();
    for (e, &(u, v)) in edges.iter().enumerate() {
        g.tick();
        out.insert(to_edge(&g, u, v), truss[e]);
    }
    Ok(out)
}

/// Edges of the k-truss: the maximal subgraph whose edges each lie in at least `k - 2`
/// triangles of it, sorted. `InvalidArgument` if `k < 2`. Undirected graphs without self-loops.
pub fn k_truss(snapshot: &Snapshot, k: usize) -> Result<Vec<Edge>> {
    if k < 2 {
        return Err(Error::InvalidArgument("k must be at least 2".into()));
    }
    let ticker = Ticker::new();
    Ok(truss_numbers(snapshot)?
        .into_iter()
        .inspect(|_| ticker.tick())
        .filter(|&(_, t)| t >= k)
        .map(|(e, _)| e)
        .collect())
}

/// Densest subgraph `(density, nodes)` maximizing `|E(S)| / |S|` (self-loops count as edges).
/// `iterations = 1` is Charikar's greedy peeling (a 1/2-approximation); more iterations run
/// Greedy++ (Boob et al.), which converges to the optimum. Undirected graphs only; nodes
/// sorted.
pub fn densest_subgraph(snapshot: &Snapshot, iterations: usize) -> Result<(f64, Vec<Arc<str>>)> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    if iterations == 0 {
        return Err(Error::InvalidArgument(
            "iterations must be at least 1".into(),
        ));
    }
    let n = g.n();
    if n == 0 {
        return Ok((0.0, Vec::new()));
    }
    let adj: Vec<Vec<usize>> = (0..n)
        .map(|v| {
            g.out(v)
                .iter()
                .map(|&u| u as usize)
                .filter(|&u| u != v)
                .collect()
        })
        .collect();
    let loops: Vec<u64> = (0..n).map(|v| u64::from(g.has_self_loop(v))).collect();
    let mut load = vec![0f64; n];
    let mut best = (-1.0f64, Vec::new());
    for _ in 0..iterations {
        // Peel by (load + current degree), recording the best prefix density.
        let mut deg: Vec<u64> = (0..n).map(|v| adj[v].len() as u64 + loops[v]).collect();
        let mut alive = vec![true; n];
        let mut edges: u64 = g.edges as u64;
        let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<(TotalF64, usize)>> = (0..n)
            .map(|v| std::cmp::Reverse((TotalF64(load[v] + deg[v] as f64), v)))
            .collect();
        let mut removed = Vec::with_capacity(n);
        let mut left = n;
        let mut best_round = (edges as f64 / n as f64, 0usize);
        while let Some(std::cmp::Reverse((TotalF64(key), v))) = heap.pop() {
            g.tick();
            if !alive[v] || key != load[v] + deg[v] as f64 {
                continue;
            }
            load[v] += deg[v] as f64;
            alive[v] = false;
            removed.push(v);
            left -= 1;
            edges -= deg[v];
            for &u in &adj[v] {
                if alive[u] {
                    deg[u] -= 1;
                    heap.push(std::cmp::Reverse((TotalF64(load[u] + deg[u] as f64), u)));
                }
            }
            if left > 0 {
                let d = edges as f64 / left as f64;
                if d > best_round.0 {
                    best_round = (d, removed.len());
                }
            }
        }
        if best_round.0 > best.0 {
            let mut gone = vec![false; n];
            for &v in &removed[..best_round.1] {
                gone[v] = true;
            }
            best = (best_round.0, (0..n).filter(|&v| !gone[v]).collect());
        }
    }
    Ok((best.0, to_ids(&g, best.1)))
}

/// Number of nodes per core number, `{k: count}` (handy for reporting).
pub fn core_histogram(snapshot: &Snapshot) -> Result<BTreeMap<usize, usize>> {
    let mut out = BTreeMap::new();
    for (_, k) in core_number(snapshot)? {
        *out.entry(k).or_insert(0) += 1;
    }
    Ok(out)
}
