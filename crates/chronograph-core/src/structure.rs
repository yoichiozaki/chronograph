//! Static structural algorithms on one snapshot: strongly connected components, topological
//! order, minimum spanning forests, bridges, articulation points and dominator trees.
//!
//! All results are deterministic and independent of insertion order: components and orders
//! are expressed in external IDs compared by UTF-8 bytes, and ties are broken by ID.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

use crate::adjacency::{NeighborIter, Neighbors};
use crate::cancel::{self, Ticker};
use crate::dominators::eval;
use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::slots::{PerNode, Slots, with_slots};
use crate::symbols::{Handle, NO_HANDLE};

const UNVISITED: u32 = u32::MAX;

/// An edge `(u, v, weight)` in external IDs.
pub type WeightedEdge = (Arc<str>, Arc<str>, u64);

/// The path of a depth-first walk with an explicit stack (no recursion): the nodes that were entered
/// and not left yet, each with the neighbors that are still to look at.
pub(crate) struct Walk<'a>(Vec<(Handle, NeighborIter<'a>)>);

/// What comes next in a [`Walk`].
pub(crate) enum Move {
    /// An entry of the adjacency of the last node of the path: that node and its neighbor. Whoever
    /// walks decides whether to [`Walk::enter`] it.
    See(Handle, Handle),
    /// All neighbors of this node have been seen, and it is no longer on the path.
    Leave(Handle),
}

impl<'a> Walk<'a> {
    pub(crate) fn new() -> Self {
        Walk(Vec::new())
    }

    #[inline]
    pub(crate) fn enter(&mut self, h: Handle, neighbors: Neighbors<'a>) {
        self.0.push((h, neighbors.iter()));
    }

    /// The last node of the path: the parent of the one that was just left.
    #[inline]
    pub(crate) fn last(&self) -> Option<Handle> {
        self.0.last().map(|f| f.0)
    }

    /// The parent of the last node of the path.
    #[inline]
    fn parent(&self) -> Option<Handle> {
        self.0.iter().nth_back(1).map(|f| f.0)
    }

    /// The next move, `None` at the end of the walk.
    #[inline]
    pub(crate) fn step(&mut self) -> Option<Move> {
        let (v, neighbors) = self.0.last_mut()?;
        let v = *v;
        Some(match neighbors.next() {
            Some(a) => Move::See(v, a.node),
            None => {
                self.0.pop();
                Move::Leave(v)
            }
        })
    }
}

/// Per-node bookkeeping of [`tarjan`]: DFS index, low link and stack membership.
pub(crate) trait TarjanMarks {
    /// DFS index, or [`UNVISITED`].
    fn index(&self, h: Handle) -> u32;
    fn low(&self, h: Handle) -> u32;
    fn on_stack(&self, h: Handle) -> bool;
    fn visit(&mut self, h: Handle, index: u32);
    fn set_low(&mut self, h: Handle, low: u32);
    fn pop(&mut self, h: Handle);
}

/// Marks in arrays (whole-graph runs).
struct DenseMarks<S> {
    index: PerNode<S, Vec<u32>>,
    low: PerNode<S, Vec<u32>>,
    on_stack: PerNode<S, Vec<bool>>,
}

impl<S: Slots> DenseMarks<S> {
    fn new(slots: S) -> Self {
        DenseMarks {
            index: slots.array(UNVISITED),
            low: slots.array(0),
            on_stack: slots.array(false),
        }
    }
}

impl<S: Slots> TarjanMarks for DenseMarks<S> {
    fn index(&self, h: Handle) -> u32 {
        self.index[h]
    }
    fn low(&self, h: Handle) -> u32 {
        self.low[h]
    }
    fn on_stack(&self, h: Handle) -> bool {
        self.on_stack[h]
    }
    fn visit(&mut self, h: Handle, index: u32) {
        self.index[h] = index;
        self.low[h] = index;
        self.on_stack[h] = true;
    }
    fn set_low(&mut self, h: Handle, low: u32) {
        self.low[h] = low;
    }
    fn pop(&mut self, h: Handle) {
        self.on_stack[h] = false;
    }
}

/// Tarjan's algorithm with an explicit stack (no recursion) over the subgraph of `state`
/// spanned by `roots` and the arcs `allow` accepts (out-adjacency of directed graphs, incident
/// edges of undirected ones). Components are returned in reverse topological order of the
/// condensation (a component is emitted before every component that has an arc into it).
/// `scanned` counts adjacency entries examined. `O(n + m)` for the explored part.
pub(crate) fn tarjan(
    state: &GraphState,
    roots: impl IntoIterator<Item = Handle>,
    mut allow: impl FnMut(Handle, Handle) -> bool,
    marks: &mut impl TarjanMarks,
    scanned: &mut u64,
) -> Vec<Vec<Handle>> {
    let mut stack: Vec<Handle> = Vec::new();
    let mut next_index = 0u32;
    let mut out = Vec::new();
    let mut walk = Walk::new();
    let ticker = Ticker::new();
    for root in roots {
        if marks.index(root) != UNVISITED {
            continue;
        }
        walk.enter(root, state.out(root));
        marks.visit(root, next_index);
        next_index += 1;
        stack.push(root);
        while let Some(step) = walk.step() {
            ticker.tick();
            let v = match step {
                Move::See(v, w) => {
                    *scanned += 1;
                    if !allow(v, w) {
                        continue;
                    }
                    if marks.index(w) == UNVISITED {
                        marks.visit(w, next_index);
                        next_index += 1;
                        stack.push(w);
                        walk.enter(w, state.out(w));
                    } else if marks.on_stack(w) {
                        let low = marks.low(v).min(marks.index(w));
                        marks.set_low(v, low);
                    }
                    continue;
                }
                Move::Leave(v) => v,
            };
            if let Some(parent) = walk.last() {
                let low = marks.low(parent).min(marks.low(v));
                marks.set_low(parent, low);
            }
            if marks.low(v) == marks.index(v) {
                let mut comp = Vec::new();
                loop {
                    let w = stack.pop().expect("Tarjan stack holds the component");
                    marks.pop(w);
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                out.push(comp);
            }
        }
    }
    out
}

/// Strongly connected components (Tarjan's algorithm with an explicit stack, no recursion).
/// On an undirected graph these are its connected components. Each component is sorted by ID;
/// components are ordered by their smallest ID. `O(n + m)` plus `O(n log n)` for sorting. For
/// components maintained across versions see [`crate::StrongComponents`].
///
/// ```
/// use chronograph_core::{Graph, strongly_connected_components};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b", "c"])?;
/// g.add_edges([("a", "b", 1), ("b", "a", 1), ("b", "c", 1)])?;
/// let sccs = strongly_connected_components(&g.commit(""));
/// let ids: Vec<Vec<&str>> = sccs.iter().map(|c| c.iter().map(|s| &**s).collect()).collect();
/// assert_eq!(ids, [vec!["a", "b"], vec!["c"]]);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn strongly_connected_components(snapshot: &Snapshot) -> Vec<Vec<Arc<str>>> {
    let state = snapshot.state();
    let names = snapshot.names();
    let roots = state.nodes.iter().map(|(h, _)| h as Handle);
    let comps = with_slots!(state, slots => {
        tarjan(state, roots, |_, _| true, &mut DenseMarks::new(slots), &mut 0)
    });
    let mut out: Vec<Vec<Arc<str>>> = comps
        .into_iter()
        .map(|comp| {
            let mut ids: Vec<Arc<str>> = comp.into_iter().map(|h| names.arc(h)).collect();
            cancel::sort(&mut ids);
            ids
        })
        .collect();
    cancel::sort_by(&mut out, |a, b| a[0].cmp(&b[0]));
    out
}

/// The lexicographically smallest topological order of a directed acyclic graph (Kahn's
/// algorithm, always taking the smallest available ID). `RequiresDirected` for undirected
/// graphs; `NotAcyclic` with one directed cycle (`[a, ..., a]`, a self-loop is `[a, a]`) if the
/// graph has one. `O((n + m) log n)`.
///
/// ```
/// use chronograph_core::{Error, Graph, topological_sort};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["shirt", "tie", "jacket", "belt"])?;
/// g.add_edges([("shirt", "tie", 1), ("tie", "jacket", 1), ("belt", "jacket", 1)])?;
/// let order = topological_sort(&g.commit(""))?;
/// assert_eq!(order.iter().map(|s| &**s).collect::<Vec<_>>(), ["belt", "shirt", "tie", "jacket"]);
/// g.add_edge("jacket", "shirt", 1)?;
/// assert!(matches!(topological_sort(&g.commit("")), Err(Error::NotAcyclic { .. })));
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn topological_sort(snapshot: &Snapshot) -> Result<Vec<Arc<str>>> {
    if !snapshot.is_directed() {
        return Err(Error::RequiresDirected);
    }
    with_slots!(snapshot.state(), slots => topological_sort_in(slots, snapshot))
}

fn topological_sort_in(slots: impl Slots, snapshot: &Snapshot) -> Result<Vec<Arc<str>>> {
    let state = snapshot.state();
    let names = snapshot.names();
    let ranks = snapshot.node_ranks(slots);
    let mut indegree = slots.array(0usize);
    let mut heap = BinaryHeap::new();
    let ticker = Ticker::new();
    for (h, _) in state.nodes.iter() {
        ticker.tick();
        let h = h as Handle;
        indegree[h] = state.inc(h).len();
        if indegree[h] == 0 {
            heap.push(Reverse((ranks[h], h)));
        }
    }
    let mut order = Vec::with_capacity(state.node_count());
    while let Some(Reverse((_, x))) = heap.pop() {
        ticker.tick();
        order.push(x);
        for a in state.out(x) {
            let d = &mut indegree[a.node];
            *d -= 1;
            if *d == 0 {
                heap.push(Reverse((ranks[a.node], a.node)));
            }
        }
    }
    if order.len() == state.node_count() {
        return Ok(order.into_iter().map(|h| names.arc(h)).collect());
    }
    // Every remaining node keeps an incoming arc from another remaining node: walk backwards
    // from the smallest remaining ID until a node repeats.
    let start = state
        .nodes
        .iter()
        .map(|(h, _)| h as Handle)
        .filter(|&h| indegree[h] > 0)
        .min_by_key(|&h| ranks[h])
        .expect("a cycle leaves nodes behind");
    let mut position = slots.array(NO_HANDLE);
    let mut walk = Vec::new();
    let mut x = start;
    while position[x] == NO_HANDLE {
        ticker.tick();
        position[x] = walk.len() as Handle;
        walk.push(x);
        x = state
            .inc(x)
            .iter()
            .map(|a| a.node)
            .find(|&p| {
                #[cfg(test)]
                crate::graph::work::add(&crate::graph::work::CYCLE_PROBES, 1);
                indegree[p] > 0
            })
            .expect("remaining nodes have a remaining predecessor");
    }
    // `walk` follows arcs backwards; the cycle is its suffix from `x`, reversed.
    let mut cycle: Vec<String> = walk[position[x] as usize..]
        .iter()
        .rev()
        .map(|&h| names.get(h).to_string())
        .collect();
    cycle.push(cycle[0].clone());
    Err(Error::NotAcyclic { cycle })
}

/// Minimum spanning forest of an undirected graph (Kruskal). Edges of equal weight are taken in
/// `(u, v)` ID order, which makes the forest unique. Returns `(u, v, weight)` with `u <= v`,
/// sorted by `(u, v)`; self-loops never belong to a forest. `RequiresUndirected` for directed
/// graphs. `O(n log n)` for uncached ID ranks and `O(m log m)` for sorting and processing the
/// edges, also in a small version of a history with many names.
///
/// ```
/// use chronograph_core::{Graph, minimum_spanning_forest};
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b", "c", "d"])?;
/// g.add_edges([("a", "b", 4), ("b", "c", 1), ("a", "c", 2), ("c", "d", 7)])?;
/// let forest = minimum_spanning_forest(&g.commit(""))?;
/// let total: u64 = forest.iter().map(|e| e.2).sum();
/// assert_eq!(total, 10);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn minimum_spanning_forest(snapshot: &Snapshot) -> Result<Vec<WeightedEdge>> {
    if snapshot.is_directed() {
        return Err(Error::RequiresUndirected);
    }
    Ok(with_slots!(snapshot.state(), slots => kruskal(slots, snapshot)))
}

fn kruskal(slots: impl Slots, snapshot: &Snapshot) -> Vec<WeightedEdge> {
    let state = snapshot.state();
    let names = snapshot.names();
    let ranks = snapshot.node_ranks(slots).values;
    // From here on, nodes are slots.
    let mut edges: Vec<(u64, u32, u32, u32, u32)> = Vec::with_capacity(state.edge_count);
    let ticker = Ticker::new();
    for (h, _) in state.nodes.iter() {
        ticker.tick();
        let u = slots.at(h as Handle);
        for a in state.out(h as Handle) {
            let v = slots.at(a.node);
            let (ru, rv) = (ranks[u], ranks[v]);
            if ru < rv {
                edges.push((a.weight(), ru, rv, u as u32, v as u32));
            }
        }
    }
    cancel::sort(&mut edges);
    let mut parent = slots.array(0u32).values;
    (0..).zip(&mut parent).for_each(|(slot, p)| *p = slot);
    fn root(parent: &mut [u32], mut x: u32) -> u32 {
        while parent[x as usize] != x {
            let up = parent[parent[x as usize] as usize];
            parent[x as usize] = up;
            x = up;
        }
        x
    }
    let mut forest = Vec::new();
    for (w, a, b, u, v) in edges {
        ticker.tick();
        let (ru, rv) = (root(&mut parent, u), root(&mut parent, v));
        if ru != rv {
            parent[ru as usize] = rv;
            forest.push((a, b, w, u, v));
        }
    }
    // The ranks are in the order of the IDs, and sort faster.
    cancel::sort(&mut forest);
    let id = |slot: u32| names.arc(slots.handle(slot as usize));
    let edges = forest.into_iter();
    edges.map(|(_, _, w, u, v)| (id(u), id(v), w)).collect()
}

/// Low-link DFS of an undirected graph: bridges (as handle pairs) and articulation points.
/// Iterative; self-loops are ignored and, the graph being simple, the edge back to the DFS
/// parent is skipped by endpoint.
fn low_links(snapshot: &Snapshot) -> (Vec<(Handle, Handle)>, Vec<Handle>) {
    with_slots!(snapshot.state(), slots => low_links_in(slots, snapshot))
}

fn low_links_in(slots: impl Slots, snapshot: &Snapshot) -> (Vec<(Handle, Handle)>, Vec<Handle>) {
    let state = snapshot.state();
    let mut disc = slots.array(UNVISITED);
    let mut low = slots.array(0u32);
    let mut cut = slots.array(false);
    let mut bridges = Vec::new();
    let mut time = 0u32;
    let mut walk = Walk::new();
    let ticker = Ticker::new();
    for (root, _) in state.nodes.iter() {
        let root = root as Handle;
        if disc[root] != UNVISITED {
            continue;
        }
        disc[root] = time;
        low[root] = time;
        time += 1;
        let mut root_children = 0;
        walk.enter(root, state.out(root));
        while let Some(step) = walk.step() {
            ticker.tick();
            match step {
                Move::See(v, w) if w == v || Some(w) == walk.parent() => {}
                Move::See(v, w) if disc[w] == UNVISITED => {
                    disc[w] = time;
                    low[w] = time;
                    time += 1;
                    if v == root {
                        root_children += 1;
                    }
                    walk.enter(w, state.out(w));
                }
                Move::See(v, w) => low[v] = low[v].min(disc[w]),
                Move::Leave(c) => {
                    let Some(p) = walk.last() else {
                        continue;
                    };
                    low[p] = low[p].min(low[c]);
                    if low[c] > disc[p] {
                        bridges.push((p, c));
                    }
                    if p != root && low[c] >= disc[p] {
                        cut[p] = true;
                    }
                }
            }
        }
        if root_children >= 2 {
            cut[root] = true;
        }
    }
    let points = (0..slots.count())
        .filter(|&slot| cut.values[slot])
        .map(|slot| slots.handle(slot))
        .collect();
    (bridges, points)
}

/// Bridges of an undirected graph: the edges whose removal increases the number of connected
/// components (Hopcroft–Tarjan low links, iterative). Returns `(u, v)` with `u <= v`, sorted;
/// self-loops are never bridges. `RequiresUndirected` for directed graphs. `O(n + m)` plus
/// sorting.
///
/// ```
/// use chronograph_core::{Graph, bridges};
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b", "c", "d"])?;
/// g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1), ("c", "d", 1)])?;
/// let found = bridges(&g.commit(""))?;
/// assert_eq!(found, vec![("c".into(), "d".into())]);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn bridges(snapshot: &Snapshot) -> Result<Vec<(Arc<str>, Arc<str>)>> {
    if snapshot.is_directed() {
        return Err(Error::RequiresUndirected);
    }
    let names = snapshot.names();
    let (found, _) = low_links(snapshot);
    let mut out: Vec<(Arc<str>, Arc<str>)> = found
        .into_iter()
        .map(|(a, b)| {
            let (x, y) = (names.arc(a), names.arc(b));
            if x <= y { (x, y) } else { (y, x) }
        })
        .collect();
    cancel::sort(&mut out);
    Ok(out)
}

/// Articulation points (cut vertices) of an undirected graph: the nodes whose removal increases
/// the number of connected components. Sorted by ID. `RequiresUndirected` for directed graphs.
/// `O(n + m)` plus sorting.
///
/// ```
/// use chronograph_core::{Graph, articulation_points};
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b", "c"])?;
/// g.add_edges([("a", "b", 1), ("b", "c", 1)])?;
/// let points = articulation_points(&g.commit(""))?;
/// assert_eq!(points, vec!["b".into()]);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn articulation_points(snapshot: &Snapshot) -> Result<Vec<Arc<str>>> {
    if snapshot.is_directed() {
        return Err(Error::RequiresUndirected);
    }
    let names = snapshot.names();
    let (_, points) = low_links(snapshot);
    let mut out: Vec<Arc<str>> = points.into_iter().map(|h| names.arc(h)).collect();
    cancel::sort(&mut out);
    Ok(out)
}

/// Immediate dominators of every node reachable from `root` (Lengauer–Tarjan with path
/// compression, iterative). A node `d` dominates `v` when every path from `root` to `v` passes
/// through `d`; the immediate dominator is the closest strict dominator, so the pairs form the
/// dominator tree rooted at `root`. Returns `(node, immediate dominator)` sorted by node,
/// without `root` and without unreachable nodes. Arcs are followed in their direction; on an
/// undirected graph every edge is usable both ways. The tree is unique. `O(n + m log n)`:
/// even if only the root is reachable, a preorder number is initialized for every node.
///
/// ```
/// use chronograph_core::{Graph, dominator_tree};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["s", "a", "b", "t"])?;
/// g.add_edges([("s", "a", 1), ("s", "b", 1), ("a", "t", 1), ("b", "t", 1)])?;
/// let tree = dominator_tree(&g.commit(""), "s")?;
/// let pairs: Vec<(&str, &str)> = tree.iter().map(|(n, d)| (&**n, &**d)).collect();
/// assert_eq!(pairs, [("a", "s"), ("b", "s"), ("t", "s")]);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn dominator_tree(snapshot: &Snapshot, root: &str) -> Result<Vec<(Arc<str>, Arc<str>)>> {
    let r = snapshot.resolve(root)?;
    Ok(with_slots!(snapshot.state(), slots => lengauer_tarjan(slots, snapshot, r)))
}

fn lengauer_tarjan(slots: impl Slots, snapshot: &Snapshot, r: Handle) -> Vec<(Arc<str>, Arc<str>)> {
    let state = snapshot.state();
    let directed = snapshot.is_directed();
    let names = snapshot.names();
    // DFS preorder numbering from 1; 0 means unreachable (and "no ancestor" below).
    let mut dfn = slots.array(0u32);
    let mut vertex: Vec<Handle> = vec![NO_HANDLE];
    let mut parent: Vec<u32> = vec![0];
    dfn[r] = 1;
    vertex.push(r);
    parent.push(0);
    let mut walk = Walk::new();
    walk.enter(r, state.out(r));
    let ticker = Ticker::new();
    while let Some(step) = walk.step() {
        ticker.tick();
        if let Move::See(v, w) = step
            && dfn[w] == 0
        {
            dfn[w] = vertex.len() as u32;
            vertex.push(w);
            parent.push(dfn[v]);
            walk.enter(w, state.out(w));
        }
    }
    let n = vertex.len() - 1;
    let mut semi: Vec<u32> = (0..=n as u32).collect();
    let mut label: Vec<u32> = (0..=n as u32).collect();
    let mut ancestor = vec![0u32; n + 1];
    let mut idom = vec![0u32; n + 1];
    let mut bucket: Vec<Vec<u32>> = vec![Vec::new(); n + 1];
    let mut path = Vec::new();
    for w in (2..=n).rev() {
        ticker.tick();
        let h = vertex[w];
        let preds = if directed { state.inc(h) } else { state.out(h) };
        for a in preds {
            let v = dfn[a.node];
            if v == 0 {
                continue;
            }
            let u = eval(v, &mut ancestor, &mut label, &semi, &mut path);
            if semi[u as usize] < semi[w] {
                semi[w] = semi[u as usize];
            }
        }
        bucket[semi[w] as usize].push(w as u32);
        let p = parent[w];
        ancestor[w] = p;
        for v in std::mem::take(&mut bucket[p as usize]) {
            let u = eval(v, &mut ancestor, &mut label, &semi, &mut path);
            idom[v as usize] = if semi[u as usize] < semi[v as usize] {
                u
            } else {
                p
            };
        }
    }
    for w in 2..=n {
        if idom[w] != semi[w] {
            idom[w] = idom[idom[w] as usize];
        }
    }
    let mut out: Vec<(Arc<str>, Arc<str>)> = (2..=n)
        .map(|w| (names.arc(vertex[w]), names.arc(vertex[idom[w] as usize])))
        .collect();
    cancel::sort(&mut out);
    out
}
