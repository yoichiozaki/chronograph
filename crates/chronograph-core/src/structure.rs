//! Static structural algorithms on one snapshot: strongly connected components, topological
//! order, minimum spanning forests, bridges, articulation points and dominator trees.
//!
//! All results are deterministic and independent of insertion order: components and orders
//! are expressed in external IDs compared by UTF-8 bytes, and ties are broken by ID.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

use crate::adjacency::NeighborIter;
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::symbols::{Handle, NO_HANDLE};

const UNVISITED: u32 = u32::MAX;

/// An edge `(u, v, weight)` in external IDs.
pub type WeightedEdge = (Arc<str>, Arc<str>, u64);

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

/// Marks in dense arrays (whole-graph runs).
pub(crate) struct DenseMarks {
    index: Vec<u32>,
    low: Vec<u32>,
    on_stack: Vec<bool>,
}

impl DenseMarks {
    pub(crate) fn new(bound: usize) -> Self {
        DenseMarks {
            index: vec![UNVISITED; bound],
            low: vec![0; bound],
            on_stack: vec![false; bound],
        }
    }
}

impl TarjanMarks for DenseMarks {
    fn index(&self, h: Handle) -> u32 {
        self.index[h as usize]
    }
    fn low(&self, h: Handle) -> u32 {
        self.low[h as usize]
    }
    fn on_stack(&self, h: Handle) -> bool {
        self.on_stack[h as usize]
    }
    fn visit(&mut self, h: Handle, index: u32) {
        self.index[h as usize] = index;
        self.low[h as usize] = index;
        self.on_stack[h as usize] = true;
    }
    fn set_low(&mut self, h: Handle, low: u32) {
        self.low[h as usize] = low;
    }
    fn pop(&mut self, h: Handle) {
        self.on_stack[h as usize] = false;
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
    // Call frames: (vertex, neighbors still to visit).
    let mut frames: Vec<(Handle, NeighborIter<'_>)> = Vec::new();
    let ticker = Ticker::new();
    for root in roots {
        if marks.index(root) != UNVISITED {
            continue;
        }
        frames.push((root, state.out(root).iter()));
        marks.visit(root, next_index);
        next_index += 1;
        stack.push(root);
        while let Some(&mut (v, ref mut neighbors)) = frames.last_mut() {
            ticker.tick();
            if let Some(a) = neighbors.next() {
                *scanned += 1;
                let w = a.node;
                if !allow(v, w) {
                    continue;
                }
                if marks.index(w) == UNVISITED {
                    marks.visit(w, next_index);
                    next_index += 1;
                    stack.push(w);
                    frames.push((w, state.out(w).iter()));
                } else if marks.on_stack(w) {
                    let low = marks.low(v).min(marks.index(w));
                    marks.set_low(v, low);
                }
                continue;
            }
            frames.pop();
            if let Some(&(parent, _)) = frames.last() {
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
    let mut marks = DenseMarks::new(state.bound);
    let roots = state.nodes.iter().map(|(h, _)| h as Handle);
    let comps = tarjan(state, roots, |_, _| true, &mut marks, &mut 0);
    let mut out: Vec<Vec<Arc<str>>> = comps
        .into_iter()
        .map(|comp| {
            let mut ids: Vec<Arc<str>> = comp.into_iter().map(|h| names.arc(h)).collect();
            ids.sort_unstable();
            ids
        })
        .collect();
    out.sort_unstable_by(|a, b| a[0].cmp(&b[0]));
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
    let state = snapshot.state();
    let names = snapshot.names();
    let ranks = snapshot.node_ranks();
    let mut indegree = vec![0usize; state.bound];
    let mut heap = BinaryHeap::new();
    let ticker = Ticker::new();
    for (h, _) in state.nodes.iter() {
        ticker.tick();
        indegree[h] = state.inc(h as Handle).len();
        if indegree[h] == 0 {
            heap.push(Reverse((ranks[h], h as Handle)));
        }
    }
    let mut order = Vec::with_capacity(state.node_count());
    while let Some(Reverse((_, x))) = heap.pop() {
        ticker.tick();
        order.push(x);
        for a in state.out(x) {
            let d = &mut indegree[a.node as usize];
            *d -= 1;
            if *d == 0 {
                heap.push(Reverse((ranks[a.node as usize], a.node)));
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
        .filter(|&h| indegree[h as usize] > 0)
        .min_by_key(|&h| ranks[h as usize])
        .expect("a cycle leaves nodes behind");
    let mut position = vec![NO_HANDLE; state.bound];
    let mut walk = Vec::new();
    let mut x = start;
    while position[x as usize] == NO_HANDLE {
        ticker.tick();
        position[x as usize] = walk.len() as Handle;
        walk.push(x);
        x = state
            .inc(x)
            .iter()
            .map(|a| a.node)
            .find(|&p| {
                #[cfg(test)]
                crate::graph::work::add(&crate::graph::work::CYCLE_PROBES, 1);
                indegree[p as usize] > 0
            })
            .expect("remaining nodes have a remaining predecessor");
    }
    // `walk` follows arcs backwards; the cycle is its suffix from `x`, reversed.
    let mut cycle: Vec<String> = walk[position[x as usize] as usize..]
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
/// graphs. Scans all `n` nodes and initializes `bound` parents, where `bound` is one past
/// the highest handle in the version's history. Allow `O(bound + n log n)` for uncached
/// ID ranks and `O(m log m)` for sorting and processing the edges.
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
    let state = snapshot.state();
    let names = snapshot.names();
    let ranks = snapshot.node_ranks();
    let mut edges: Vec<(u64, u32, u32, Handle, Handle)> = Vec::with_capacity(state.edge_count);
    let ticker = Ticker::new();
    for (h, _) in state.nodes.iter() {
        ticker.tick();
        let u = h as Handle;
        for a in state.out(u) {
            let (ru, rv) = (ranks[u as usize], ranks[a.node as usize]);
            if ru < rv {
                edges.push((a.weight(), ru, rv, u, a.node));
            }
        }
    }
    cancel::sort(&mut edges);
    let mut parent: Vec<Handle> = (0..state.bound as Handle).collect();
    #[cfg(test)]
    crate::graph::work::add(&HANDLE_SLOTS, parent.len());
    fn root(parent: &mut [Handle], mut x: Handle) -> Handle {
        while parent[x as usize] != x {
            let up = parent[parent[x as usize] as usize];
            parent[x as usize] = up;
            x = up;
        }
        x
    }
    let mut forest = Vec::new();
    for (w, _, _, u, v) in edges {
        ticker.tick();
        let (ru, rv) = (root(&mut parent, u), root(&mut parent, v));
        if ru != rv {
            parent[ru as usize] = rv;
            forest.push((names.arc(u), names.arc(v), w));
        }
    }
    cancel::sort_by(&mut forest, |a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    Ok(forest)
}

/// Low-link DFS of an undirected graph: bridges (as handle pairs) and articulation points.
/// Iterative; self-loops are ignored and, the graph being simple, the edge back to the DFS
/// parent is skipped by endpoint.
fn low_links(snapshot: &Snapshot) -> (Vec<(Handle, Handle)>, Vec<Handle>) {
    let state = snapshot.state();
    let n = state.bound;
    let mut disc = vec![UNVISITED; n];
    let mut low = vec![0u32; n];
    let mut cut = vec![false; n];
    let mut bridges = Vec::new();
    let mut time = 0u32;
    // Frames: (vertex, DFS parent, neighbors still to visit).
    let mut frames: Vec<(Handle, Handle, NeighborIter<'_>)> = Vec::new();
    let ticker = Ticker::new();
    for (root, _) in state.nodes.iter() {
        let root = root as Handle;
        if disc[root as usize] != UNVISITED {
            continue;
        }
        disc[root as usize] = time;
        low[root as usize] = time;
        time += 1;
        let mut root_children = 0;
        frames.push((root, NO_HANDLE, state.out(root).iter()));
        while let Some(&mut (v, parent, ref mut neighbors)) = frames.last_mut() {
            ticker.tick();
            if let Some(a) = neighbors.next() {
                let w = a.node;
                if w == v || w == parent {
                    continue;
                }
                if disc[w as usize] == UNVISITED {
                    disc[w as usize] = time;
                    low[w as usize] = time;
                    time += 1;
                    if v == root {
                        root_children += 1;
                    }
                    frames.push((w, v, state.out(w).iter()));
                } else {
                    low[v as usize] = low[v as usize].min(disc[w as usize]);
                }
                continue;
            }
            frames.pop();
            if parent != NO_HANDLE {
                let (p, c) = (parent as usize, v as usize);
                low[p] = low[p].min(low[c]);
                if low[c] > disc[p] {
                    bridges.push((parent, v));
                }
                if parent != root && low[c] >= disc[p] {
                    cut[p] = true;
                }
            }
        }
        if root_children >= 2 {
            cut[root as usize] = true;
        }
    }
    let points = (0..n as Handle).filter(|&h| cut[h as usize]).collect();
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
    out.sort_unstable();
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
    out.sort_unstable();
    Ok(out)
}

/// Immediate dominators of every node reachable from `root` (Lengauer–Tarjan with path
/// compression, iterative). A node `d` dominates `v` when every path from `root` to `v` passes
/// through `d`; the immediate dominator is the closest strict dominator, so the pairs form the
/// dominator tree rooted at `root`. Returns `(node, immediate dominator)` sorted by node,
/// without `root` and without unreachable nodes. Arcs are followed in their direction; on an
/// undirected graph every edge is usable both ways. The tree is unique. `O(bound + m log n)`:
/// even if only the root is reachable, preorder numbers are initialized up to `bound`, one
/// past the highest handle in the version's history.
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
    let state = snapshot.state();
    let directed = snapshot.is_directed();
    let names = snapshot.names();
    // DFS preorder numbering from 1; 0 means unreachable (and "no ancestor" below).
    let mut dfn = vec![0u32; state.bound];
    #[cfg(test)]
    crate::graph::work::add(&HANDLE_SLOTS, dfn.len());
    let mut vertex: Vec<Handle> = vec![NO_HANDLE];
    let mut parent: Vec<u32> = vec![0];
    dfn[r as usize] = 1;
    vertex.push(r);
    parent.push(0);
    let mut frames: Vec<(Handle, NeighborIter<'_>)> = vec![(r, state.out(r).iter())];
    let ticker = Ticker::new();
    while let Some(&mut (v, ref mut neighbors)) = frames.last_mut() {
        ticker.tick();
        if let Some(a) = neighbors.next() {
            let w = a.node;
            if dfn[w as usize] == 0 {
                dfn[w as usize] = vertex.len() as u32;
                vertex.push(w);
                parent.push(dfn[v as usize]);
                frames.push((w, state.out(w).iter()));
            }
            continue;
        }
        frames.pop();
    }
    let n = vertex.len() - 1;
    let mut semi: Vec<u32> = (0..=n as u32).collect();
    let mut label: Vec<u32> = (0..=n as u32).collect();
    let mut ancestor = vec![0u32; n + 1];
    let mut idom = vec![0u32; n + 1];
    let mut bucket: Vec<Vec<u32>> = vec![Vec::new(); n + 1];
    let mut path = Vec::new();
    let mut eval = |v: u32, ancestor: &mut Vec<u32>, label: &mut Vec<u32>, semi: &[u32]| -> u32 {
        if ancestor[v as usize] == 0 {
            return v;
        }
        path.clear();
        let mut x = v;
        while ancestor[ancestor[x as usize] as usize] != 0 {
            path.push(x);
            x = ancestor[x as usize];
        }
        for &y in path.iter().rev() {
            let a = ancestor[y as usize];
            if semi[label[a as usize] as usize] < semi[label[y as usize] as usize] {
                label[y as usize] = label[a as usize];
            }
            ancestor[y as usize] = ancestor[a as usize];
        }
        label[v as usize]
    };
    for w in (2..=n).rev() {
        ticker.tick();
        let h = vertex[w];
        let preds = if directed { state.inc(h) } else { state.out(h) };
        for a in preds {
            let v = dfn[a.node as usize];
            if v == 0 {
                continue;
            }
            let u = eval(v, &mut ancestor, &mut label, &semi);
            if semi[u as usize] < semi[w] {
                semi[w] = semi[u as usize];
            }
        }
        bucket[semi[w] as usize].push(w as u32);
        let p = parent[w];
        ancestor[w] = p;
        for v in std::mem::take(&mut bucket[p as usize]) {
            let u = eval(v, &mut ancestor, &mut label, &semi);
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
    out.sort_unstable();
    Ok(out)
}

#[cfg(test)]
thread_local! {
    static HANDLE_SLOTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn static_work_grows_with_isolates_even_without_edges() {
    use crate::graph::work::{BUCKET_VIEWS, INDEX_SLOTS, SORTED_NODE_LISTS, take};
    use crate::{Graph, PageRankOptions, label_propagation, pagerank};

    let mut g = Graph::undirected();
    g.add_node("root").unwrap();
    let root = g.commit("");
    // Leave a gap so the dense arrays and the node scans have different sizes.
    root.branch().add_nodes(["x", "y", "z"]).unwrap();
    for (start, n) in [(1, 1), (1, 2), (2, 64)] {
        g.add_nodes((start..n).rev().map(|i| format!("i{i}")))
            .unwrap();
        let s = g.commit("");
        let bound = if n == 1 { 1 } else { n + 3 };
        take(&BUCKET_VIEWS);
        assert!(minimum_spanning_forest(&s).unwrap().is_empty());
        assert_eq!((take(&BUCKET_VIEWS), take(&HANDLE_SLOTS)), (n, bound));
        assert!(dominator_tree(&s, "root").unwrap().is_empty());
        assert_eq!((take(&BUCKET_VIEWS), take(&HANDLE_SLOTS)), (1, bound));

        take(&SORTED_NODE_LISTS);
        take(&INDEX_SLOTS);
        let pr = pagerank(&s, PageRankOptions::new()).unwrap();
        assert_eq!((pr.iterations(), pr.scores().len()), (1, n));
        assert_eq!((take(&SORTED_NODE_LISTS), take(&INDEX_SLOTS)), (1, bound));
        let lp = label_propagation(&s, 10);
        assert_eq!((lp.iterations(), lp.labels().len()), (1, n));
        assert_eq!((take(&SORTED_NODE_LISTS), take(&INDEX_SLOTS)), (1, bound));
    }
}
