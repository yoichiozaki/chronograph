//! Flows and cuts: maximum flow and minimum cut (Dinic), local and global edge and node
//! connectivity (Even; Esfahanian–Hakimi), minimum edge and node cuts, global minimum cut
//! (Stoer–Wagner), Gomory–Hu trees (Gusfield) and minimum-cost flow (successive shortest paths
//! with potentials).
//!
//! Edge weights are capacities (or 1 per edge for connectivity); an undirected edge carries
//! flow in either direction up to its capacity.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::sync::Arc;

use super::frozen::Frozen;
use super::potentials::reduced;
use super::{Edge, FlowEdge, Halves, require_nodes, require_undirected, to_edge, to_ids};
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// A flow network: arcs stored in pairs (arc `2i` and its reverse `2i + 1`).
pub(crate) struct Network {
    head: Vec<usize>,
    to: Vec<usize>,
    cap: Vec<u128>,
    next: Vec<usize>,
    level: Vec<usize>,
    iter: Vec<usize>,
}

const END: usize = usize::MAX;

impl Network {
    pub(crate) fn new(n: usize) -> Self {
        Network {
            head: vec![END; n],
            to: Vec::new(),
            cap: Vec::new(),
            next: Vec::new(),
            level: vec![0; n],
            iter: vec![0; n],
        }
    }

    /// Adds arc `u -> v` with capacity `c` and reverse capacity `rc`; returns the arc id.
    pub(crate) fn add(&mut self, u: usize, v: usize, c: u128, rc: u128) -> usize {
        let id = self.to.len();
        for (a, b, cap) in [(u, v, c), (v, u, rc)] {
            self.to.push(b);
            self.cap.push(cap);
            self.next.push(self.head[a]);
            self.head[a] = self.to.len() - 1;
        }
        id
    }

    /// Puts the arcs of every node in the order of the nodes that they lead to, those of the edges that come to it
    /// included. Of two arcs to the same node, the one of the edge from the smaller node is the first.
    fn sort_rows(&mut self) {
        let ticker = Ticker::new();
        let mut row = Vec::new();
        for x in 0..self.head.len() {
            let mut e = self.head[x];
            while e != END {
                row.push(e);
                e = self.next[e];
            }
            ticker.tick_by(1 + row.len());
            // (An even arc runs along its edge, an odd one back.)
            let key = |e: usize| (self.to[e], if e.is_multiple_of(2) { x } else { self.to[e] });
            cancel::sort_by(&mut row, |&a, &b| key(a).cmp(&key(b)));
            self.head[x] = END;
            for e in row.drain(..).rev() {
                self.next[e] = self.head[x];
                self.head[x] = e;
            }
        }
    }

    fn bfs(&mut self, s: usize, t: usize) -> bool {
        self.level.iter_mut().for_each(|l| *l = usize::MAX);
        self.level[s] = 0;
        let mut queue = VecDeque::from([s]);
        let ticker = Ticker::new();
        ticker.tick_by(self.level.len() / 64);
        while let Some(x) = queue.pop_front() {
            ticker.tick();
            let mut e = self.head[x];
            while e != END {
                let y = self.to[e];
                if self.cap[e] > 0 && self.level[y] == usize::MAX {
                    self.level[y] = self.level[x] + 1;
                    queue.push_back(y);
                }
                e = self.next[e];
            }
        }
        self.level[t] != usize::MAX
    }

    /// Blocking flow by iterative depth-first search, at most `limit`.
    fn blocking(&mut self, s: usize, t: usize, limit: u128) -> u128 {
        let mut total = 0;
        let mut path: Vec<usize> = Vec::new();
        let mut x = s;
        let ticker = Ticker::new();
        while total < limit {
            ticker.tick();
            if x == t {
                ticker.tick_by(path.len() / 16);
                let push = path
                    .iter()
                    .map(|&e| self.cap[e])
                    .min()
                    .unwrap_or(0)
                    .min(limit - total);
                for &e in &path {
                    self.cap[e] -= push;
                    self.cap[e ^ 1] += push;
                }
                total += push;
                path.clear();
                x = s;
                continue;
            }
            let mut advanced = false;
            while self.iter[x] != END {
                ticker.tick();
                let e = self.iter[x];
                let y = self.to[e];
                if self.cap[e] > 0 && self.level[y] == self.level[x] + 1 {
                    path.push(e);
                    x = y;
                    advanced = true;
                    break;
                }
                self.iter[x] = self.next[e];
            }
            if !advanced {
                if x == s {
                    break;
                }
                // Dead end: retreat and skip the arc that led here.
                self.level[x] = usize::MAX;
                if let Some(e) = path.pop() {
                    x = self.to[e ^ 1];
                    self.iter[x] = self.next[self.iter[x]];
                }
            }
        }
        total
    }

    /// Maximum flow value from `s` to `t`, stopping early once `limit` is reached.
    pub(crate) fn max_flow(&mut self, s: usize, t: usize, limit: u128) -> u128 {
        if s == t {
            return 0;
        }
        let mut flow = 0;
        while flow < limit && self.bfs(s, t) {
            self.iter.copy_from_slice(&self.head);
            let f = self.blocking(s, t, limit - flow);
            if f == 0 {
                break;
            }
            flow += f;
        }
        flow
    }

    /// Nodes reachable from `s` in the residual network (the source side of a minimum cut).
    pub(crate) fn source_side(&self, s: usize) -> Vec<bool> {
        let mut seen = vec![false; self.head.len()];
        seen[s] = true;
        let mut stack = vec![s];
        let ticker = Ticker::new();
        while let Some(x) = stack.pop() {
            ticker.tick();
            let mut e = self.head[x];
            while e != END {
                let y = self.to[e];
                if self.cap[e] > 0 && !seen[y] {
                    seen[y] = true;
                    stack.push(y);
                }
                e = self.next[e];
            }
        }
        seen
    }
}

/// The flow network of a graph: capacities from weights (or 1 per edge when `unit`).
fn network(g: &Frozen, unit: bool) -> (Network, Vec<(usize, usize, usize)>) {
    let mut net = Network::new(g.n());
    let mut arcs = Vec::new();
    // (`add` puts an arc before the others of its node.)
    for (u, v, w) in g.edge_list().into_iter().rev() {
        g.tick();
        if u == v {
            continue;
        }
        let c = if unit { 1 } else { u128::from(w) };
        let id = net.add(u, v, c, if g.directed { 0 } else { c });
        arcs.push((u, v, id));
    }
    (net, arcs)
}

/// A maximum flow whose searches go to the smallest node first, so that it does not depend on how the graph was
/// made: its value, and the network and its edges after it. Only the flow on the edges needs that. The value and the
/// side of the source are the same for every maximum flow.
fn ordered_flow(g: &Frozen, s: usize, t: usize) -> (u128, Network, Vec<(usize, usize, usize)>) {
    let (mut net, arcs) = network(g, false);
    // (The rows of an undirected graph are in order.)
    if g.directed {
        net.sort_rows();
    }
    (net.max_flow(s, t, u128::MAX), net, arcs)
}

/// Maximum flow from `source` to `sink` with edge weights as capacities: the flow value and the
/// positive flow on each edge as `(u, v, flow)` in the direction it runs, sorted.
pub fn maximum_flow(
    snapshot: &Snapshot,
    source: &str,
    sink: &str,
) -> Result<(u128, Vec<FlowEdge>)> {
    let g = snapshot.frozen();
    let (s, t) = (g.index(source)?, g.index(sink)?);
    distinct(s, t)?;
    let (value, net, arcs) = ordered_flow(&g, s, t);
    Ok((value, flow_edges(&g, &net, arcs)))
}

/// The positive flow on each edge in the direction it runs, sorted.
fn flow_edges(g: &Frozen, net: &Network, arcs: Vec<(usize, usize, usize)>) -> Vec<FlowEdge> {
    let mut flows = Vec::new();
    for (u, v, id) in arcs {
        // Net flow along u -> v: residual of the reverse arc minus its initial capacity.
        let reverse_initial = if g.directed {
            0
        } else {
            u128::from(g.weight(u, v).unwrap_or(0))
        };
        let back = net.cap[id + 1];
        if back > reverse_initial {
            flows.push((g.id(u), g.id(v), back - reverse_initial));
        } else if back < reverse_initial {
            flows.push((g.id(v), g.id(u), reverse_initial - back));
        }
    }
    cancel::sort(&mut flows);
    flows
}

/// The two sides of the cut around `s` in the residual network of a maximum flow.
fn cut_sides(g: &Frozen, net: &Network, s: usize) -> Halves {
    let side = net.source_side(s);
    (
        to_ids(g, (0..g.n()).filter(|&v| side[v])),
        to_ids(g, (0..g.n()).filter(|&v| !side[v])),
    )
}

/// The results of [`maximum_flow`] and [`minimum_cut`] from one computation: the value, which is
/// also the capacity of the cut, the flow on each edge and the partition.
pub fn maximum_flow_minimum_cut(
    snapshot: &Snapshot,
    source: &str,
    sink: &str,
) -> Result<(u128, Vec<FlowEdge>, Halves)> {
    let g = snapshot.frozen();
    let (s, t) = (g.index(source)?, g.index(sink)?);
    distinct(s, t)?;
    let (value, net, arcs) = ordered_flow(&g, s, t);
    let cut = cut_sides(&g, &net, s);
    Ok((value, flow_edges(&g, &net, arcs), cut))
}

fn distinct(s: usize, t: usize) -> Result<()> {
    if s == t {
        Err(Error::InvalidArgument("source and sink must differ".into()))
    } else {
        Ok(())
    }
}

/// Value of a maximum flow from `source` to `sink`.
pub fn maximum_flow_value(snapshot: &Snapshot, source: &str, sink: &str) -> Result<u128> {
    let g = snapshot.frozen();
    let (s, t) = (g.index(source)?, g.index(sink)?);
    distinct(s, t)?;
    Ok(network(&g, false).0.max_flow(s, t, u128::MAX))
}

/// Minimum `source`–`sink` cut: its capacity and the partition `(reachable, rest)` with the
/// source side as the nodes reachable from `source` in the residual network, each sorted.
pub fn minimum_cut(snapshot: &Snapshot, source: &str, sink: &str) -> Result<(u128, Halves)> {
    let g = snapshot.frozen();
    let (s, t) = (g.index(source)?, g.index(sink)?);
    distinct(s, t)?;
    let (mut net, _) = network(&g, false);
    let value = net.max_flow(s, t, u128::MAX);
    Ok((value, cut_sides(&g, &net, s)))
}

/// Edge connectivity: the fewest edges whose removal disconnects `t` from `s`, or with neither
/// given the whole graph (strongly, if directed). 0 for fewer than two nodes.
pub fn edge_connectivity(snapshot: &Snapshot, s: Option<&str>, t: Option<&str>) -> Result<usize> {
    let g = snapshot.frozen();
    match (s, t) {
        (Some(s), Some(t)) => {
            let (a, b) = (g.index(s)?, g.index(t)?);
            distinct(a, b)?;
            Ok(network(&g, true).0.max_flow(a, b, u128::MAX) as usize)
        }
        (None, None) => Ok(global_edge_cut(&g).0),
        _ => Err(Error::InvalidArgument(
            "give both s and t, or neither".into(),
        )),
    }
}

/// The edges that leave the source side of `s` after a maximum flow, from that side to the other.
/// A directed edge back into the side is none of them.
fn crossing(
    g: &Frozen,
    net: &Network,
    arcs: &[(usize, usize, usize)],
    s: usize,
) -> Vec<(usize, usize)> {
    let side = net.source_side(s);
    arcs.iter()
        .filter_map(|&(u, v, _)| match (side[u], side[v]) {
            (true, false) => Some((u, v)),
            (false, true) if !g.directed => Some((v, u)),
            _ => None,
        })
        .collect()
}

/// Global minimum edge cut size and one cut (as arcs/edges).
fn global_edge_cut(g: &Frozen) -> (usize, Vec<(usize, usize)>) {
    let n = g.n();
    if n < 2 {
        return (0, Vec::new());
    }
    let mut best = (usize::MAX, Vec::new());
    let pairs: Vec<(usize, usize)> = if g.directed {
        (0..n).map(|i| (i, (i + 1) % n)).collect()
    } else {
        (1..n).map(|v| (0, v)).collect()
    };
    let (mut net, arcs) = network(g, true);
    let unused = net.cap.clone();
    for (a, b) in pairs {
        net.cap.copy_from_slice(&unused);
        let f = net.max_flow(a, b, best.0 as u128) as usize;
        if f < best.0 {
            best = (f, crossing(g, &net, &arcs, a));
        }
    }
    best
}

/// A minimum edge cut separating `t` from `s` (or the whole graph without `s` and `t`), as
/// edges `(u, v)` (`u <= v` if undirected), sorted.
pub fn minimum_edge_cut(
    snapshot: &Snapshot,
    s: Option<&str>,
    t: Option<&str>,
) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    let cut = match (s, t) {
        (Some(s), Some(t)) => {
            let (a, b) = (g.index(s)?, g.index(t)?);
            distinct(a, b)?;
            let (mut net, arcs) = network(&g, true);
            net.max_flow(a, b, u128::MAX);
            crossing(&g, &net, &arcs, a)
        }
        (None, None) => global_edge_cut(&g).1,
        _ => {
            return Err(Error::InvalidArgument(
                "give both s and t, or neither".into(),
            ));
        }
    };
    let mut edges: Vec<Edge> = cut.into_iter().map(|(u, v)| to_edge(&g, u, v)).collect();
    cancel::sort(&mut edges);
    Ok(edges)
}

/// Split network for node connectivity: node `v` becomes `v` (in) -> `v + n` (out) with
/// capacity 1, every edge `u -> v` an arc `u + n -> v` (both ways if undirected) with capacity
/// `edge_cap`: 1 as in NetworkX's auxiliary digraph, or `n` so that minimum cuts consist of
/// node arcs only.
fn split_network(g: &Frozen, edge_cap: u128) -> Network {
    let n = g.n();
    let mut net = Network::new(2 * n);
    for v in 0..n {
        net.add(v, v + n, 1, 0);
    }
    for (u, v, _) in g.edge_list() {
        g.tick();
        if u == v {
            continue;
        }
        net.add(u + n, v, edge_cap, 0);
        if !g.directed {
            net.add(v + n, u, edge_cap, 0);
        }
    }
    net
}

/// Node connectivity: the fewest nodes whose removal disconnects `t` from `s` (internally
/// disjoint paths; an edge between them counts as one path), or with neither given the whole
/// graph (Esfahanian–Hakimi; `n - 1` for a complete graph).
pub fn node_connectivity(snapshot: &Snapshot, s: Option<&str>, t: Option<&str>) -> Result<usize> {
    let g = snapshot.frozen();
    match (s, t) {
        (Some(s), Some(t)) => {
            let (a, b) = (g.index(s)?, g.index(t)?);
            distinct(a, b)?;
            Ok(split_network(&g, 1).max_flow(a + g.n(), b, u128::MAX) as usize)
        }
        (None, None) => Ok(global_node_connectivity(&g)),
        _ => Err(Error::InvalidArgument(
            "give both s and t, or neither".into(),
        )),
    }
}

fn all_nbrs(g: &Frozen, v: usize) -> Vec<usize> {
    g.both(v)
        .into_iter()
        .map(|u| u as usize)
        .filter(|&u| u != v)
        .collect()
}

fn global_node_connectivity(g: &Frozen) -> usize {
    node_connectivity_with_pair(g).0
}

/// Global node connectivity and a pair of nodes attaining it (none when the bound is the
/// minimum degree of a complete graph or the graph is disconnected or tiny).
fn node_connectivity_with_pair(g: &Frozen) -> (usize, Option<(usize, usize)>) {
    let n = g.n();
    if n < 2 {
        return (0, None);
    }
    let connected = if g.directed {
        super::components::tarjan(g).len() == 1
    } else {
        super::components::weak_components(g).len() == 1
    };
    if !connected {
        return (0, None);
    }
    let deg = |v: usize| {
        if g.directed {
            g.inc(v).len() + g.out(v).len()
        } else {
            all_nbrs(g, v).len()
        }
    };
    let mut net = split_network(g, 1);
    let unused = net.cap.clone();
    let mut consider = |a: usize, b: usize, k: &mut usize, pair: &mut Option<(usize, usize)>| {
        net.cap.copy_from_slice(&unused);
        let c = net.max_flow(a + n, b, *k as u128 + 1) as usize;
        if c < *k || (c == *k && pair.is_none()) {
            *k = c;
            *pair = Some((a, b));
        }
    };
    let v = (0..n).min_by_key(|&v| (deg(v), v)).unwrap_or(0);
    let mut pair = None;
    if g.directed {
        // The minimum over the ordered pairs without an edge (n - 1 if there are none), of which these are enough: what a
        // minimum cut leaves falls into A and B without an edge from A to B. The node v is in A, or in B, or in the cut.
        // Then an edge comes to it from A and one leads to B, or the cut could do without it.
        let mut k = n - 1;
        for w in (0..n).filter(|&w| w != v) {
            for (a, b) in [(v, w), (w, v)] {
                if !g.has_edge(a, b) {
                    consider(a, b, &mut k, &mut pair);
                }
            }
        }
        for (a, b) in g
            .inc(v)
            .iter()
            .flat_map(|a| g.out(v).iter().map(move |b| (*a as usize, *b as usize)))
        {
            if a != b && a != v && b != v && !g.has_edge(a, b) {
                consider(a, b, &mut k, &mut pair);
            }
        }
        return (k, pair);
    }
    let mut k = deg(v);
    let nv = all_nbrs(g, v);
    let mut is_nbr = vec![false; n];
    for &u in &nv {
        is_nbr[u] = true;
    }
    for w in 0..n {
        if w != v && !is_nbr[w] {
            consider(v, w, &mut k, &mut pair);
        }
    }
    for (i, &x) in nv.iter().enumerate() {
        for &y in &nv[i + 1..] {
            if g.has_edge(x, y) {
                continue;
            }
            consider(x, y, &mut k, &mut pair);
        }
    }
    (k, pair)
}

/// A minimum node cut separating `t` from `s` (which must not be adjacent), or of the whole
/// graph without `s` and `t`; sorted. `InvalidArgument` when no node cut exists (equal or adjacent
/// `s` and `t`, a disconnected graph, or a complete graph).
pub fn minimum_node_cut(
    snapshot: &Snapshot,
    s: Option<&str>,
    t: Option<&str>,
) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    let n = g.n();
    let cut_between = |a: usize, b: usize| -> Option<Vec<usize>> {
        if a == b || g.has_edge(a, b) || (!g.directed && g.has_edge(b, a)) {
            return None;
        }
        let mut net = split_network(&g, n as u128 + 1);
        net.max_flow(a + n, b, u128::MAX);
        let side = net.source_side(a + n);
        Some((0..n).filter(|&v| side[v] && !side[v + n]).collect())
    };
    let cut = match (s, t) {
        (Some(s), Some(t)) => {
            let (a, b) = (g.index(s)?, g.index(t)?);
            distinct(a, b)?;
            cut_between(a, b).ok_or_else(|| {
                Error::InvalidArgument("there is no node cut between adjacent nodes".into())
            })?
        }
        (None, None) => {
            let (_, pair) = node_connectivity_with_pair(&g);
            pair.and_then(|(a, b)| cut_between(a, b))
                .ok_or_else(|| Error::InvalidArgument("the graph has no node cut".into()))?
        }
        _ => {
            return Err(Error::InvalidArgument(
                "give both s and t, or neither".into(),
            ));
        }
    };
    Ok(to_ids(&g, cut))
}

/// Global minimum cut of a connected undirected graph (Stoer–Wagner, `O(n m + n^2 log n)`):
/// the cut weight (edge counts when not `weighted`) and the partition, each side sorted.
/// `NotConnected` if the graph is disconnected; `InvalidArgument` for fewer than two nodes.
pub fn stoer_wagner(snapshot: &Snapshot, weighted: bool) -> Result<(u128, Halves)> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    if n < 2 {
        return Err(Error::InvalidArgument(
            "a minimum cut needs at least two nodes".into(),
        ));
    }
    if super::components::weak_components(&g).len() != 1 {
        return Err(Error::NotConnected("the graph is not connected".into()));
    }
    // Contracted adjacency: maps from super node to weight.
    let mut adj: Vec<std::collections::BTreeMap<usize, u128>> = vec![Default::default(); n];
    for (u, v, w) in g.edge_list() {
        if u != v {
            let w = if weighted { u128::from(w) } else { 1 };
            *adj[u].entry(v).or_insert(0) += w;
            *adj[v].entry(u).or_insert(0) += w;
        }
    }
    let mut members: Vec<Vec<usize>> = (0..n).map(|v| vec![v]).collect();
    let mut alive: Vec<bool> = vec![true; n];
    let mut best = (u128::MAX, Vec::new());
    for phase in 0..n - 1 {
        let start = (0..n).find(|&v| alive[v]).unwrap_or(0);
        g.tick_by(1 + n / 32);
        let mut in_a = vec![false; n];
        let mut key = vec![0u128; n];
        let mut heap = BinaryHeap::new();
        heap.push((0u128, Reverse(start)));
        let (mut prev, mut last) = (start, start);
        let remaining = n - phase;
        let mut added = 0;
        while let Some((k, Reverse(v))) = heap.pop() {
            g.tick();
            if in_a[v] || k != key[v] && v != start {
                continue;
            }
            in_a[v] = true;
            added += 1;
            prev = last;
            last = v;
            if added == remaining {
                break;
            }
            for (&u, &w) in &adj[v] {
                if alive[u] && !in_a[u] {
                    key[u] += w;
                    heap.push((key[u], Reverse(u)));
                }
            }
        }
        let cut = key[last];
        if cut < best.0 {
            best = (cut, members[last].clone());
        }
        // Merge `last` into `prev`.
        let moved = std::mem::take(&mut adj[last]);
        for (u, w) in moved {
            g.tick();
            adj[u].remove(&last);
            if u != prev {
                *adj[prev].entry(u).or_insert(0) += w;
                *adj[u].entry(prev).or_insert(0) += w;
            }
        }
        let moved_members = std::mem::take(&mut members[last]);
        members[prev].extend(moved_members);
        alive[last] = false;
    }
    let mut side = vec![false; n];
    for &v in &best.1 {
        side[v] = true;
    }
    Ok((
        best.0,
        (
            to_ids(&g, (0..n).filter(|&v| !side[v])),
            to_ids(&g, (0..n).filter(|&v| side[v])),
        ),
    ))
}

/// Gomory–Hu cut tree of an undirected graph (Gusfield's algorithm, `n - 1` maximum flows):
/// tree edges `(u, v, cut)` with `u <= v`, sorted. The minimum cut between any two nodes is the
/// smallest weight on their tree path, and removing a tree edge splits the nodes into a
/// minimum cut of that weight. Weights are capacities.
pub fn gomory_hu_tree(snapshot: &Snapshot) -> Result<Vec<FlowEdge>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    require_nodes(&g, "a Gomory–Hu tree")?;
    let n = g.n();
    let mut parent = vec![0usize; n];
    let mut weight = vec![0u128; n];
    let (mut net, _) = network(&g, false);
    let unused = net.cap.clone();
    for s in 1..n {
        let t = parent[s];
        net.cap.copy_from_slice(&unused);
        let value = net.max_flow(s, t, u128::MAX);
        let side = net.source_side(s);
        weight[s] = value;
        for v in 0..n {
            if v != s && side[v] && parent[v] == t {
                parent[v] = s;
            }
        }
        if side[parent[t]] && t != 0 {
            parent[s] = parent[t];
            parent[t] = s;
            weight[s] = weight[t];
            weight[t] = value;
        }
    }
    let mut edges: Vec<(usize, usize, u128)> = (1..n)
        .map(|v| (v.min(parent[v]), v.max(parent[v]), weight[v]))
        .collect();
    edges.sort_unstable();
    Ok(edges
        .into_iter()
        .map(|(u, v, w)| (g.id(u), g.id(v), w))
        .collect())
}

/// Minimum-cost flow meeting node demands (negative demand = supply): edge weights are costs
/// per unit, `capacity(u, v)` the capacity of each edge (`None` = unbounded; both directions
/// of an undirected edge). Successive shortest paths with potentials. Returns the total cost
/// and the positive flows `(u, v, flow)`, sorted. `InvalidArgument` if the demands repeat a node,
/// do not sum to zero or cannot be met; `Overflow` if the total supply or the total cost
/// does not fit its type.
pub fn min_cost_flow(
    snapshot: &Snapshot,
    demand: &[(&str, i128)],
    capacity: &dyn Fn(&str, &str) -> Option<u128>,
) -> Result<(u128, Vec<FlowEdge>)> {
    let g = snapshot.frozen();
    let n = g.n();
    let mut need = vec![0i128; n];
    let mut seen = vec![false; n];
    for (v, d) in demand {
        let i = g.index(v)?;
        if std::mem::replace(&mut seen[i], true) {
            return Err(super::duplicate_node(v));
        }
        need[i] = *d;
    }
    // Total supply and total demand, each `None` if it exceeds u128.
    let total = |positive: bool| {
        need.iter()
            .filter(|&&d| (d > 0) == positive && d != 0)
            .try_fold(0u128, |sum, d| sum.checked_add(d.unsigned_abs()))
    };
    let supply = match (total(false), total(true)) {
        (Some(supply), Some(demand)) if supply == demand => supply,
        (None, None) => return Err(Error::Overflow("demand")),
        _ => {
            return Err(Error::InvalidArgument(
                "the demands must sum to zero".into(),
            ));
        }
    };
    // Residual graph with a super source S (n) and super sink T (n + 1).
    struct Arc2 {
        to: usize,
        cap: u128,
        cost: i128,
    }
    let mut arcs: Vec<Arc2> = Vec::new();
    let mut out: Vec<Vec<usize>> = vec![Vec::new(); n + 2];
    let add = |arcs: &mut Vec<Arc2>,
               out: &mut Vec<Vec<usize>>,
               u: usize,
               v: usize,
               cap: u128,
               cost: i128| {
        out[u].push(arcs.len());
        arcs.push(Arc2 { to: v, cap, cost });
        out[v].push(arcs.len());
        arcs.push(Arc2 {
            to: u,
            cap: 0,
            cost: -cost,
        });
    };
    let mut edge_arcs = Vec::new();
    for (u, v, w) in g.edge_list() {
        if u == v {
            continue;
        }
        g.tick();
        let cap = capacity(&g.ids[u], &g.ids[v]).unwrap_or(supply);
        let id = arcs.len();
        add(&mut arcs, &mut out, u, v, cap, i128::from(w));
        edge_arcs.push((u, v, id));
        if !g.directed {
            let id = arcs.len();
            add(&mut arcs, &mut out, v, u, cap, i128::from(w));
            edge_arcs.push((v, u, id));
        }
    }
    let (s, t) = (n, n + 1);
    for v in 0..n {
        if need[v] < 0 {
            add(&mut arcs, &mut out, s, v, need[v].unsigned_abs(), 0);
        } else if need[v] > 0 {
            add(&mut arcs, &mut out, v, t, need[v].unsigned_abs(), 0);
        }
    }
    // See `potentials.rs`.
    let mut pot = vec![0i128; n + 2];
    let mut sent = 0u128;
    while sent < supply {
        g.tick_by(1 + n / 32);
        let mut dist = vec![i128::MAX; n + 2];
        let mut via = vec![usize::MAX; n + 2];
        dist[s] = 0;
        let mut heap = BinaryHeap::from([Reverse((0i128, s))]);
        while let Some(Reverse((d, x))) = heap.pop() {
            g.tick();
            if d > dist[x] {
                continue;
            }
            for &a in &out[x] {
                let arc = &arcs[a];
                if arc.cap == 0 {
                    continue;
                }
                let nd = d + reduced(arc.cost, pot[x], pot[arc.to]);
                if nd < dist[arc.to] {
                    dist[arc.to] = nd;
                    via[arc.to] = a;
                    heap.push(Reverse((nd, arc.to)));
                }
            }
        }
        if dist[t] == i128::MAX {
            return Err(Error::InvalidArgument("the demands cannot be met".into()));
        }
        for v in 0..n + 2 {
            if dist[v] != i128::MAX {
                pot[v] += dist[v];
            }
        }
        let mut push = supply - sent;
        let mut v = t;
        while v != s {
            let a = via[v];
            push = push.min(arcs[a].cap);
            v = arcs[a ^ 1].to;
        }
        let mut v = t;
        while v != s {
            let a = via[v];
            arcs[a].cap -= push;
            arcs[a ^ 1].cap += push;
            v = arcs[a ^ 1].to;
        }
        sent += push;
    }
    let mut flows: Vec<(usize, usize, u128)> = edge_arcs
        .into_iter()
        .filter_map(|(u, v, a)| {
            let f = arcs[a ^ 1].cap;
            (f > 0).then_some((u, v, f))
        })
        .collect();
    // Cancel opposite flows on an undirected edge.
    if !g.directed {
        let mut net: std::collections::BTreeMap<(usize, usize), (u128, u128)> = Default::default();
        for (u, v, f) in flows {
            let entry = net.entry((u.min(v), u.max(v))).or_insert((0, 0));
            if u < v {
                entry.0 = f;
            } else {
                entry.1 = f;
            }
        }
        flows = net
            .into_iter()
            .filter(|&(_, (f, b))| f != b)
            .map(|((a, b), (f, r))| if f > r { (a, b, f - r) } else { (b, a, r - f) })
            .collect();
    }
    flows.sort_unstable();
    // The objective of the final flow; every flow and cost is nonnegative.
    let cost = flows
        .iter()
        .try_fold(0u128, |sum, &(u, v, f)| {
            u128::from(g.weight(u, v).unwrap_or(0))
                .checked_mul(f)
                .and_then(|c| sum.checked_add(c))
        })
        .ok_or(Error::Overflow("flow cost"))?;
    Ok((
        cost,
        flows
            .into_iter()
            .map(|(u, v, f)| (g.id(u), g.id(v), f))
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Graph;

    fn snapshot(directed: bool, nodes: &[&str], edges: &[(&str, &str, u64)]) -> Snapshot {
        let mut g = Graph::new(directed);
        g.add_nodes(nodes.iter().copied()).unwrap();
        g.add_edges(edges.iter().copied()).unwrap();
        g.commit("test")
    }

    fn unbounded(_: &str, _: &str) -> Option<u128> {
        None
    }

    #[test]
    fn the_arcs_of_a_network_are_in_order() {
        let mut rng = 1u64;
        let mut below = |n: u64| {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            (rng >> 33) % n
        };
        for directed in [true, false].repeat(20) {
            let mut g = Graph::new(directed);
            for _ in 0..80 {
                let (u, v) = (below(12), below(12));
                // (Some are there already.)
                let _ = g.add_edge(&format!("n{u:02}"), &format!("n{v:02}"), 1 + below(5));
            }
            let g = g.commit("test").frozen();
            let (mut net, arcs) = network(&g, false);
            if directed {
                net.sort_rows();
            }
            let mut ends = vec![(0, 0); 2 * arcs.len()];
            for &(u, v, e) in &arcs {
                (ends[e], ends[e + 1]) = ((u, v), (u, v));
            }
            let mut seen = 0;
            for x in 0..g.n() {
                let mut row = Vec::new();
                let mut e = net.head[x];
                while e != END {
                    let (u, v) = ends[e];
                    assert_eq!(
                        (x, net.to[e]),
                        if e.is_multiple_of(2) { (u, v) } else { (v, u) }
                    );
                    row.push((net.to[e], u));
                    e = net.next[e];
                }
                assert!(row.is_sorted(), "{row:?}");
                seen += row.len();
            }
            assert_eq!(seen, 2 * arcs.len());
        }
    }

    #[test]
    fn duplicate_demand_keys_are_rejected() {
        let s = snapshot(true, &["a", "b"], &[("a", "b", 1)]);
        for (x, y) in [(0, -1), (-1, 0), (i128::MAX, 1)] {
            assert!(matches!(
                min_cost_flow(&s, &[("a", x), ("b", 1), ("a", y)], &unbounded),
                Err(Error::InvalidArgument(_))
            ));
        }
    }

    #[test]
    fn min_cost_flow_checks_its_arithmetic() {
        let half = 1i128 << 126;
        for directed in [true, false] {
            // The cost 4 * 2**126 = 2**128 does not fit u128.
            let s = snapshot(directed, &["a", "b"], &[("a", "b", 4)]);
            assert_eq!(
                min_cost_flow(&s, &[("a", -half), ("b", half)], &unbounded).unwrap_err(),
                Error::Overflow("flow cost")
            );
            // Costs on both sides of i128::MAX that fit u128 are exact.
            for (w, f, want) in [
                (1, i128::MAX, i128::MAX as u128),
                (2, half, 1u128 << 127),
                (3, half, 3u128 << 126),
            ] {
                let s = snapshot(directed, &["a", "b"], &[("a", "b", w)]);
                let (cost, flows) = min_cost_flow(&s, &[("a", -f), ("b", f)], &unbounded).unwrap();
                assert_eq!(cost, want);
                assert_eq!(flows, [(Arc::from("a"), Arc::from("b"), f as u128)]);
            }
        }
        let s = snapshot(true, &["a", "b", "c", "d", "e"], &[]);
        // Positive demands only, summing to 2**128: unbalanced, not zero.
        let max = i128::MAX;
        assert!(matches!(
            min_cost_flow(&s, &[("a", max), ("b", max), ("c", 2)], &unbounded),
            Err(Error::InvalidArgument(_))
        ));
        // Supply and demand both beyond u128.
        assert_eq!(
            min_cost_flow(
                &s,
                &[
                    ("a", i128::MIN),
                    ("b", i128::MIN),
                    ("c", max),
                    ("d", max),
                    ("e", 2)
                ],
                &unbounded
            )
            .unwrap_err(),
            Error::Overflow("demand")
        );
        // i128::MIN as a supply.
        let s = snapshot(true, &["a", "b", "c"], &[("a", "b", 1), ("a", "c", 0)]);
        let demand = [("a", i128::MIN), ("b", half), ("c", half)];
        let (cost, flows) = min_cost_flow(&s, &demand, &unbounded).unwrap();
        assert_eq!(cost, half as u128);
        let ends: Vec<(&str, &str, u128)> =
            flows.iter().map(|(u, v, f)| (&**u, &**v, *f)).collect();
        assert_eq!(ends, [("a", "b", half as u128), ("a", "c", half as u128)]);
    }
}
