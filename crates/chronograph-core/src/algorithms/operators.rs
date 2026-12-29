//! Graph operators: subgraphs, ego graphs, complement, reverse, conversions between directed
//! and undirected graphs, set operations, line graphs, products, powers, contraction,
//! quotient graphs and relabeling.
//!
//! Every operator returns a new snapshot (the root of a new lineage). Node IDs of composite
//! nodes (line graph edges, product pairs) are the parts joined by a separator.
//!
//! Operators that keep nodes and edges one for one keep their attributes: [`subgraph`],
//! [`edge_subgraph`], [`ego_graph`], [`reverse`], [`to_directed`] (both arcs of an edge),
//! [`relabel_nodes`], [`union`], [`disjoint_union`] and [`compose`] (where `b`'s value of a key
//! wins, as in NetworkX). The others create or merge nodes and edges and return graphs without
//! attributes. A multigraph is read through its projection, so its nodes keep their
//! attributes but its edges do not.
//!
//! Products, line graphs and complements can be far larger than their operands. Their sizes are
//! checked before anything is built: more nodes than one version can hold (`2^32 - 2`) give
//! [`Error::CapacityExceeded`], and nodes or edges that cannot be allocated [`Error::Overflow`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::frozen::{Frozen, HandleIndex};
use super::generators::{edges_fit, nodes, nodes_product, nodes_sum, room};
use super::search::{INF, search};
use super::{known, new_snapshot, require_directed, require_undirected};
use crate::attrs::Attrs;
use crate::cancel::{self, Large, Ticker, poll};
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};
use crate::symbols::Handle;

type Edges = Vec<(Arc<str>, Arc<str>, u64)>;

/// A node with the attributes it keeps.
type AttrNode = (Arc<str>, Option<Arc<Attrs>>);

/// An edge with its weight and the attributes it keeps.
type AttrEdge = (Arc<str>, Arc<str>, u64, Option<Arc<Attrs>>);

/// The node and edge attributes of a snapshot, by node index of its frozen view.
struct Attributes {
    directed: bool,
    nodes: Vec<Option<Arc<Attrs>>>,
    edges: HashMap<(usize, usize), Arc<Attrs>>,
}

impl Attributes {
    /// Reads the attributes in one pass (see [`HandleIndex`]); edge attributes only from a
    /// simple graph (a multigraph's projected edges stand for several parallel edges).
    fn of(snapshot: &Snapshot, g: &Frozen) -> Attributes {
        let state = snapshot.state();
        let nodes = g
            .handles
            .iter()
            .map(|&h| {
                g.tick();
                state.node_attr_map(h).cloned()
            })
            .collect();
        let mut edges = HashMap::new();
        if !snapshot.is_multigraph() && state.edge_attrs.len() > 0 {
            let index = HandleIndex::new(&g.handles, g.edges, state.bound);
            for (owner, bucket) in state.edge_attrs.iter() {
                let Some(bucket) = bucket else { continue };
                let u = index.get(owner as Handle) as usize;
                for (other, attrs) in bucket.iter() {
                    g.tick();
                    let v = index.get(*other) as usize;
                    edges.insert(Attributes::key(g.directed, u, v), attrs.clone());
                }
            }
        }
        Attributes {
            directed: g.directed,
            nodes,
            edges,
        }
    }

    fn key(directed: bool, u: usize, v: usize) -> (usize, usize) {
        if directed || u <= v { (u, v) } else { (v, u) }
    }

    fn node(&self, v: usize) -> Option<Arc<Attrs>> {
        poll();
        self.nodes[v].clone()
    }

    fn edge(&self, u: usize, v: usize) -> Option<Arc<Attrs>> {
        poll();
        self.edges
            .get(&Attributes::key(self.directed, u, v))
            .cloned()
    }
}

/// `a`'s attributes updated by `b`'s (`b` wins on a shared key).
fn merged(a: Option<Arc<Attrs>>, b: Option<Arc<Attrs>>) -> Option<Arc<Attrs>> {
    match (a, b) {
        (Some(a), Some(b)) => Some(Arc::new(
            a.iter()
                .chain(b.iter())
                .map(|(k, x)| (k.clone(), x.clone()))
                .collect(),
        )),
        (a, None) => a,
        (None, b) => b,
    }
}

/// A new root snapshot with attributed nodes and edges (see [`new_snapshot`]).
fn attributed_snapshot(
    directed: bool,
    nodes: &[AttrNode],
    edges: &[AttrEdge],
    message: &str,
) -> Result<Snapshot> {
    let mut graph = Graph::new(directed).draft();
    graph.add_nodes(nodes.iter().map(|(v, _)| &**v))?;
    graph.add_edges(edges.iter().map(|(u, v, w, _)| (&**u, &**v, *w)))?;
    graph.set_node_attrs(nodes.iter().flat_map(|(v, attrs)| {
        attrs
            .iter()
            .flat_map(move |a| a.iter().map(move |(k, x)| (&**v, &**k, x.clone())))
    }))?;
    graph.set_edge_attrs(edges.iter().flat_map(|(u, v, _, attrs)| {
        attrs
            .iter()
            .flat_map(move |a| a.iter().map(move |(k, x)| (&**u, &**v, &**k, x.clone())))
    }))?;
    Ok(graph.commit(message))
}

/// The subgraph of `g` induced by the nodes with `keep`, with their attributes.
fn induced(snapshot: &Snapshot, g: &Frozen, keep: &[bool], message: &str) -> Result<Snapshot> {
    let attrs = Attributes::of(snapshot, g);
    let nodes: Vec<AttrNode> = (0..g.n())
        .filter(|&v| keep[v])
        .map(|v| (g.id(v), attrs.node(v)))
        .collect();
    let edges: Vec<AttrEdge> = g
        .edge_list()
        .into_iter()
        .filter(|&(u, v, _)| keep[u] && keep[v])
        .map(|(u, v, w)| (g.id(u), g.id(v), w, attrs.edge(u, v)))
        .collect();
    attributed_snapshot(g.directed, &nodes, &edges, message)
}

/// The subgraph induced by `nodes` (every edge between two of them), with their attributes.
pub fn subgraph(snapshot: &Snapshot, nodes: &[&str]) -> Result<Snapshot> {
    let g = snapshot.frozen();
    let mut keep = vec![false; g.n()];
    for v in g.indexes(nodes)? {
        keep[v] = true;
    }
    induced(snapshot, &g, &keep, "subgraph")
}

/// The subgraph formed by `edges` (which must exist) and their endpoints, with their
/// attributes.
pub fn edge_subgraph(snapshot: &Snapshot, edges: &[(&str, &str)]) -> Result<Snapshot> {
    let g = snapshot.frozen();
    let mut nodes = BTreeSet::new();
    let mut picked = BTreeMap::new();
    for (u, v) in edges {
        let (a, b) = (g.index(u)?, g.index(v)?);
        let w = g
            .weight(a, b)
            .ok_or_else(|| Error::EdgeNotFound(u.to_string(), v.to_string()))?;
        let (a, b) = if g.directed || a <= b { (a, b) } else { (b, a) };
        nodes.insert(a);
        nodes.insert(b);
        picked.insert((a, b), w);
    }
    let attrs = Attributes::of(snapshot, &g);
    let nodes: Vec<AttrNode> = nodes
        .into_iter()
        .map(|v| (g.id(v), attrs.node(v)))
        .collect();
    let edges: Vec<AttrEdge> = picked
        .into_iter()
        .map(|((a, b), w)| (g.id(a), g.id(b), w, attrs.edge(a, b)))
        .collect();
    attributed_snapshot(g.directed, &nodes, &edges, "edge subgraph")
}

/// Ego graph: the subgraph induced by the nodes within `radius` of `center` (path length with
/// `weighted`, hops otherwise), without `center` unless `include_center`, with their
/// attributes. Distances follow edge directions in a directed graph, unless `undirected`: then
/// they are measured in the undirected version of [`to_undirected`] (the smaller weight of two
/// opposite arcs), as NetworkX measures them in `G.to_undirected()`.
pub fn ego_graph(
    snapshot: &Snapshot,
    center: &str,
    radius: u128,
    include_center: bool,
    undirected: bool,
    weighted: bool,
) -> Result<Snapshot> {
    let g = snapshot.frozen();
    let c = g.index(center)?;
    let reach = if undirected && g.directed {
        // Same node indexes: the undirected version keeps every node.
        let view = to_undirected(snapshot, false)?;
        search(&view.frozen(), &[c], weighted, false, Some(radius), None).dist
    } else {
        search(&g, &[c], weighted, false, Some(radius), None).dist
    };
    let mut keep: Vec<bool> = reach.iter().map(|&d| d != INF).collect();
    keep[c] = include_center;
    induced(snapshot, &g, &keep, "ego graph")
}

/// Complement: the same nodes with an edge (weight 1) between every pair of distinct nodes
/// that are not adjacent (ordered pairs if directed); self-loops are dropped.
pub fn complement(snapshot: &Snapshot) -> Result<Snapshot> {
    let g = snapshot.frozen();
    edges_fit(complement_edges(&g))?;
    let mut edges: Large<Edges> = Large::new(Vec::new());
    for (u, v) in missing_pairs(&g) {
        edges.push((g.id(u), g.id(v), 1));
    }
    new_snapshot(g.directed, &g.ids, &edges, "complement")
}

/// Walk the gaps between successive neighbors in each sorted row.
pub(super) fn missing_pairs(g: &Frozen) -> impl Iterator<Item = (usize, usize)> + '_ {
    (0..g.n()).flat_map(move |u| {
        let mut start = if g.directed { 0 } else { u + 1 };
        g.out(u)
            .iter()
            .map(|&v| v as usize)
            .chain([g.n()])
            .flat_map(move |end| {
                let gap = start..end;
                start = start.max(end.saturating_add(1));
                gap.filter(move |&v| u != v).map(move |v| {
                    g.tick();
                    (u, v)
                })
            })
    })
}

/// The number of edges that are not self-loops.
fn plain_edges(g: &Frozen) -> u128 {
    (g.edges - (0..g.n()).filter(|&v| g.has_self_loop(v)).count()) as u128
}

/// The number of edges of the complement.
pub(super) fn complement_edges(g: &Frozen) -> u128 {
    let n = g.n() as u128;
    let pairs = n * n.saturating_sub(1);
    let pairs = if g.directed { pairs } else { pairs / 2 };
    pairs - plain_edges(g)
}

/// The directed graph with every edge reversed (attributes kept).
pub fn reverse(snapshot: &Snapshot) -> Result<Snapshot> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let attrs = Attributes::of(snapshot, &g);
    let nodes: Vec<AttrNode> = (0..g.n()).map(|v| (g.id(v), attrs.node(v))).collect();
    let edges: Vec<AttrEdge> = g
        .edge_list()
        .into_iter()
        .map(|(u, v, w)| (g.id(v), g.id(u), w, attrs.edge(u, v)))
        .collect();
    attributed_snapshot(true, &nodes, &edges, "reverse")
}

/// The undirected version of a directed graph: one edge per adjacent pair, keeping the smaller
/// weight when both directions exist; with `reciprocal`, only pairs adjacent in both
/// directions. Without attributes (merging two arcs' attributes would need a policy).
pub fn to_undirected(snapshot: &Snapshot, reciprocal: bool) -> Result<Snapshot> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let mut merged: BTreeMap<(usize, usize), (u64, u8)> = BTreeMap::new();
    for (u, v, w) in g.edge_list() {
        g.tick();
        let key = (u.min(v), u.max(v));
        let e = merged.entry(key).or_insert((w, 0));
        e.0 = e.0.min(w);
        e.1 += if u == v { 2 } else { 1 };
    }
    let edges: Edges = merged
        .into_iter()
        .filter(|&(_, (_, count))| !reciprocal || count >= 2)
        .map(|((a, b), (w, _))| (g.id(a), g.id(b), w))
        .collect();
    new_snapshot(false, &g.ids, &edges, "to undirected")
}

/// The directed version of an undirected graph: both arcs for every edge, with its weight and
/// attributes.
pub fn to_directed(snapshot: &Snapshot) -> Result<Snapshot> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let attrs = Attributes::of(snapshot, &g);
    let nodes: Vec<AttrNode> = (0..g.n()).map(|v| (g.id(v), attrs.node(v))).collect();
    let mut edges = Vec::new();
    for (u, v, w) in g.edge_list() {
        let a = attrs.edge(u, v);
        edges.push((g.id(u), g.id(v), w, a.clone()));
        if u != v {
            edges.push((g.id(v), g.id(u), w, a));
        }
    }
    attributed_snapshot(true, &nodes, &edges, "to directed")
}

fn same_kind(a: &Frozen, b: &Frozen) -> Result<()> {
    if a.directed == b.directed {
        Ok(())
    } else {
        Err(Error::DirectednessMismatch)
    }
}

/// The weights of the edges by their ends.
type EdgeMap = Large<BTreeMap<(Arc<str>, Arc<str>), u64>>;

fn edge_map(g: &Frozen) -> EdgeMap {
    let mut out: EdgeMap = Large::new(BTreeMap::new());
    out.extend(g.edge_list().into_iter().map(|(u, v, w)| {
        g.tick();
        ((g.id(u), g.id(v)), w)
    }));
    out
}

fn key(directed: bool, u: &Arc<str>, v: &Arc<str>) -> (Arc<str>, Arc<str>) {
    if directed || u <= v {
        (u.clone(), v.clone())
    } else {
        (v.clone(), u.clone())
    }
}

/// Union of graphs with disjoint node sets (`InvalidArgument` if they share a node), with
/// their attributes.
pub fn union(a: &Snapshot, b: &Snapshot) -> Result<Snapshot> {
    let ticker = Ticker::new();
    let (ga, gb) = (a.frozen(), b.frozen());
    same_kind(&ga, &gb)?;
    let shared = |v: &&Arc<str>| {
        ticker.tick();
        ga.find(v).is_some()
    };
    if let Some(v) = gb.ids.iter().find(shared) {
        return Err(Error::InvalidArgument(format!(
            "the node sets are not disjoint ({v:?} is in both); use compose or disjoint_union"
        )));
    }
    compose(a, b)
}

/// Disjoint union: the nodes of `a` prefixed with `"0-"` and those of `b` with `"1-"`, with
/// their attributes.
pub fn disjoint_union(a: &Snapshot, b: &Snapshot) -> Result<Snapshot> {
    let (ga, gb) = (a.frozen(), b.frozen());
    same_kind(&ga, &gb)?;
    nodes_sum(ga.n(), gb.n())?;
    let mut nodes: Large<Vec<AttrNode>> = Large::new(Vec::new());
    let mut edges: Large<Vec<AttrEdge>> = Large::new(Vec::new());
    for (prefix, s, g) in [("0-", a, &ga), ("1-", b, &gb)] {
        let attrs = Attributes::of(s, g);
        let name = |v: usize| -> Arc<str> {
            g.tick();
            format!("{prefix}{}", g.ids[v]).into()
        };
        nodes.extend((0..g.n()).map(|v| (name(v), attrs.node(v))));
        edges.extend(
            g.edge_list()
                .into_iter()
                .map(|(u, v, w)| (name(u), name(v), w, attrs.edge(u, v))),
        );
    }
    attributed_snapshot(ga.directed, &nodes, &edges, "disjoint union")
}

/// `CapacityExceeded` unless one version can hold the nodes of both graphs. To be asked before anything
/// is built.
fn nodes_union(a: &Frozen, b: &Frozen) -> Result<usize> {
    let ticker = Ticker::new();
    let shared = b
        .ids
        .iter()
        .inspect(|_| ticker.tick())
        .filter(|v| a.find(v).is_some());
    nodes_sum(a.n(), b.n() - shared.count())
}

/// Composition: all nodes and edges of both graphs; edges of `b` keep `b`'s weight, and the
/// attributes of a shared node or edge are `a`'s updated by `b`'s (as NetworkX's `compose`).
pub fn compose(a: &Snapshot, b: &Snapshot) -> Result<Snapshot> {
    let (ga, gb) = (a.frozen(), b.frozen());
    same_kind(&ga, &gb)?;
    nodes_union(&ga, &gb)?;
    let (aa, ab) = (Attributes::of(a, &ga), Attributes::of(b, &gb));
    let ids: BTreeSet<Arc<str>> = ga.ids.iter().chain(&gb.ids).cloned().collect();
    let nodes: Vec<AttrNode> = ids
        .into_iter()
        .map(|id| {
            let x = ga.find(&id).and_then(|v| aa.node(v));
            let y = gb.find(&id).and_then(|v| ab.node(v));
            (id, merged(x, y))
        })
        .collect();
    type Merged = (u64, Option<Arc<Attrs>>);
    let mut edges: BTreeMap<(Arc<str>, Arc<str>), Merged> = BTreeMap::new();
    for (u, v, w) in ga.edge_list() {
        edges.insert((ga.id(u), ga.id(v)), (w, aa.edge(u, v)));
    }
    for (u, v, w) in gb.edge_list() {
        let entry = edges.entry((gb.id(u), gb.id(v))).or_insert((w, None));
        entry.0 = w;
        entry.1 = merged(entry.1.take(), ab.edge(u, v));
    }
    let edges: Vec<AttrEdge> = edges
        .into_iter()
        .map(|((u, v), (w, attrs))| (u, v, w, attrs))
        .collect();
    attributed_snapshot(ga.directed, &nodes, &edges, "compose")
}

/// Intersection: the nodes of both and the edges present in both (with `a`'s weights),
/// without attributes (as NetworkX's `intersection`).
pub fn intersection(a: &Snapshot, b: &Snapshot) -> Result<Snapshot> {
    let ticker = Ticker::new();
    let (ga, gb) = (a.frozen(), b.frozen());
    same_kind(&ga, &gb)?;
    let ids: Vec<Arc<str>> = ga
        .ids
        .iter()
        .filter(|v| gb.find(v).is_some())
        .cloned()
        .collect();
    let (own, other) = (edge_map(&ga), edge_map(&gb));
    let edges = own
        .iter()
        .inspect(|_| ticker.tick())
        .filter(|((u, v), _)| other.contains_key(&key(ga.directed, u, v)))
        .map(|((u, v), &w)| (u.clone(), v.clone(), w));
    let edges = Large::new(cancel::collect(edges));
    new_snapshot(ga.directed, &ids, &edges, "intersection")
}

/// Difference: the nodes of `a` and its edges that are not edges of `b`.
pub fn difference(a: &Snapshot, b: &Snapshot) -> Result<Snapshot> {
    let ticker = Ticker::new();
    let (ga, gb) = (a.frozen(), b.frozen());
    same_kind(&ga, &gb)?;
    let (own, other) = (edge_map(&ga), edge_map(&gb));
    let edges = own
        .iter()
        .inspect(|_| ticker.tick())
        .filter(|((u, v), _)| !other.contains_key(&key(ga.directed, u, v)))
        .map(|((u, v), &w)| (u.clone(), v.clone(), w));
    let edges = Large::new(cancel::collect(edges));
    new_snapshot(ga.directed, &ga.ids, &edges, "difference")
}

/// Symmetric difference: the nodes of both and the edges in exactly one of them.
pub fn symmetric_difference(a: &Snapshot, b: &Snapshot) -> Result<Snapshot> {
    let ticker = Ticker::new();
    let (ga, gb) = (a.frozen(), b.frozen());
    same_kind(&ga, &gb)?;
    nodes_union(&ga, &gb)?;
    let (ea, eb) = (edge_map(&ga), edge_map(&gb));
    let nodes: BTreeSet<Arc<str>> = ga.ids.iter().chain(&gb.ids).cloned().collect();
    let mut edges: Large<Edges> = Large::new(Vec::new());
    for (own, other) in [(&ea, &eb), (&eb, &ea)] {
        edges.extend(
            own.iter()
                .inspect(|_| ticker.tick())
                .filter(|(k, _)| !other.contains_key(k))
                .map(|((u, v), &w)| (u.clone(), v.clone(), w)),
        );
    }
    let ids: Vec<Arc<str>> = nodes.into_iter().collect();
    new_snapshot(ga.directed, &ids, &edges, "symmetric difference")
}

fn pair_id(u: &str, v: &str, separator: &str) -> Arc<str> {
    format!("{u}{separator}{v}").into()
}

/// `InvalidArgument` if two of the IDs made by [`pair_id`] are equal. The IDs themselves tell, and not
/// whether a part contains the separator: longer separators can also overlap with the parts.
fn distinct(ids: &[Arc<str>], separator: &str) -> Result<()> {
    let ticker = Ticker::new();
    let mut seen = HashSet::with_capacity(ids.len());
    for id in ids {
        ticker.tick();
        if !seen.insert(&**id) {
            return Err(Error::InvalidArgument(format!(
                "the separator {separator:?} gives two nodes the ID {id:?}: choose a character that is in no node ID"
            )));
        }
    }
    Ok(())
}

/// Line graph: a node `u<sep>v` per edge, adjacent when the edges share an endpoint (if
/// directed: when the head of one is the tail of the other). Weights 1. `InvalidArgument` if two
/// edges would get the same ID; a separator of one character that is in no ID always works.
pub fn line_graph(snapshot: &Snapshot, separator: &str) -> Result<Snapshot> {
    let g = snapshot.frozen();
    nodes(g.edges)?;
    edges_fit(line_graph_edges(&g))?;
    let list = g.edge_list();
    let ids: Vec<Arc<str>> = list
        .iter()
        .map(|&(u, v, _)| {
            g.tick();
            pair_id(&g.ids[u], &g.ids[v], separator)
        })
        .collect();
    distinct(&ids, separator)?;
    let mut at: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, &(u, v, _)) in list.iter().enumerate() {
        g.tick();
        at.entry(u).or_default().push(i);
        if !g.directed && u != v {
            at.entry(v).or_default().push(i);
        }
    }
    let mut pairs = room(line_graph_edges(&g), "edge count")?;
    if g.directed {
        for (i, &(_, v, _)) in list.iter().enumerate() {
            if let Some(next) = at.get(&v) {
                for &j in next {
                    g.tick();
                    pairs.push((i, j));
                }
            }
        }
    } else {
        for list in at.values() {
            for (x, &i) in list.iter().enumerate() {
                for &j in &list[x + 1..] {
                    g.tick();
                    pairs.push((i.min(j), i.max(j)));
                }
            }
        }
    }
    cancel::sort(&mut pairs);
    pairs.dedup();
    let edges = pairs
        .into_iter()
        .inspect(|_| g.tick())
        .filter(|&(i, j)| i != j || g.directed)
        .map(|(i, j)| (ids[i].clone(), ids[j].clone(), 1));
    let edges = Large::new(cancel::collect(edges));
    new_snapshot(g.directed, &ids, &edges, "line graph")
}

/// The number of edges of the line graph: a pair of edges for each node that they share (if
/// directed, of an arc into it and an arc out of it).
fn line_graph_edges(g: &Frozen) -> u128 {
    let pairs = |v| {
        let d = g.out(v).len() as u128;
        if g.directed {
            g.inc(v).len() as u128 * d
        } else {
            d * d.saturating_sub(1) / 2
        }
    };
    (0..g.n()).map(pairs).sum()
}

/// The k-th power: an edge (weight 1) between distinct nodes at hop distance at most `k`
/// (undirected graphs). A breadth-first search from every node reads the adjacency of the nodes
/// within `k - 1` hops of it and nothing else, so the work is the sum of those sizes.
pub fn power(snapshot: &Snapshot, k: u128) -> Result<Snapshot> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    if k == 0 {
        return Err(Error::InvalidArgument("k must be positive".into()));
    }
    let mut edges: Large<Edges> = Large::new(Vec::new());
    // The last search that reached each node, and the nodes the current one reached.
    let mut reached_by = vec![usize::MAX; g.n()];
    let mut ball = Vec::new();
    for u in 0..g.n() {
        reached_by[u] = u;
        ball.clear();
        ball.push(u);
        let mut layer = 0..1;
        let mut hops = 0;
        while hops < k && !layer.is_empty() {
            for i in layer.clone() {
                for &y in g.out(ball[i]) {
                    let y = y as usize;
                    if reached_by[y] != u {
                        reached_by[y] = u;
                        ball.push(y);
                    }
                }
            }
            layer = layer.end..ball.len();
            hops += 1;
        }
        // Every pair once, from its smaller node.
        ball.retain(|&v| v > u);
        ball.sort_unstable();
        edges
            .try_reserve(ball.len())
            .map_err(|_| Error::Overflow("edge count"))?;
        edges.extend(ball.iter().map(|&v| (g.id(u), g.id(v), 1)));
    }
    new_snapshot(false, &g.ids, &edges, "power")
}

#[derive(Clone, Copy)]
enum Product {
    Cartesian,
    Tensor,
    Strong,
    Lexicographic,
}

/// The number of edges of a product whose nodes fit a version, so that nothing here overflows.
fn product_edges(a: &Frozen, b: &Frozen, kind: Product) -> u128 {
    let (na, nb) = (a.n() as u128, b.n() as u128);
    let (ea, eb) = (plain_edges(a), plain_edges(b));
    let (la, lb) = (a.edges as u128 - ea, b.edges as u128 - eb);
    // The self-loops of both factors meet at the pairs of their nodes.
    let cartesian = ea * nb + na * eb + la * nb + na * lb - la * lb;
    // Undirected edges cross in two ways.
    let crossing = ea * eb * if a.directed { 1 } else { 2 };
    match kind {
        Product::Cartesian => cartesian,
        Product::Tensor => crossing + ea * lb + la * eb + la * lb,
        Product::Strong => cartesian + crossing,
        Product::Lexicographic => {
            // A self-loop joins all nodes of its copy of the second factor with each other.
            let copy = if a.directed {
                nb * nb
            } else {
                nb * (nb + 1) / 2
            };
            ea * nb * nb + la * copy + (na - la) * (eb + lb)
        }
    }
}

fn product(a: &Snapshot, b: &Snapshot, kind: Product, separator: &str) -> Result<Snapshot> {
    let ticker = Ticker::new();
    let (ga, gb) = (a.frozen(), b.frozen());
    same_kind(&ga, &gb)?;
    let directed = ga.directed;
    let (na, nb) = (ga.n(), gb.n());
    let n = nodes_product(na, nb)?;
    edges_fit(product_edges(&ga, &gb, kind))?;
    let mut ids: Large<Vec<Arc<str>>> = Large::new(room(n as u128, "node count")?);
    // Node `(x, y)` is number `x * nb + y`.
    let id = |x: usize, y: usize| x * nb + y;
    for x in &ga.ids {
        ids.extend(gb.ids.iter().map(|y| {
            ticker.tick();
            pair_id(x, y, separator)
        }));
    }
    distinct(&ids, separator)?;
    let mut edges: Large<BTreeSet<(usize, usize)>> = Large::new(BTreeSet::new());
    let mut add = |u: usize, v: usize| {
        ticker.tick();
        edges.insert(if directed || u <= v { (u, v) } else { (v, u) });
    };
    let arcs = |g: &Frozen| -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (u, v, _) in g.edge_list() {
            out.push((u, v));
            if !g.directed && u != v {
                out.push((v, u));
            }
        }
        out
    };
    let (aa, ab) = (arcs(&ga), arcs(&gb));
    let cartesian = |add: &mut dyn FnMut(usize, usize)| {
        for &(x1, x2) in &aa {
            for y in 0..nb {
                add(id(x1, y), id(x2, y));
            }
        }
        for x in 0..na {
            for &(y1, y2) in &ab {
                add(id(x, y1), id(x, y2));
            }
        }
    };
    let tensor = |add: &mut dyn FnMut(usize, usize)| {
        for &(x1, x2) in &aa {
            for &(y1, y2) in &ab {
                add(id(x1, y1), id(x2, y2));
            }
        }
    };
    match kind {
        Product::Cartesian => cartesian(&mut add),
        Product::Tensor => tensor(&mut add),
        Product::Strong => {
            cartesian(&mut add);
            tensor(&mut add);
        }
        Product::Lexicographic => {
            for &(x1, x2) in &aa {
                for y1 in 0..nb {
                    for y2 in 0..nb {
                        add(id(x1, y1), id(x2, y2));
                    }
                }
            }
            for x in 0..na {
                for &(y1, y2) in &ab {
                    add(id(x, y1), id(x, y2));
                }
            }
        }
    }
    let edges = edges
        .iter()
        .map(|&(u, v)| (ids[u].clone(), ids[v].clone(), 1));
    let edges: Large<Edges> = Large::new(cancel::collect(edges.inspect(|_| ticker.tick())));
    new_snapshot(directed, &ids, &edges, "product")
}

/// Cartesian product: `(a1, b1) ~ (a2, b2)` when one coordinate is equal and the other
/// adjacent. Product nodes are `a<sep>b`. `InvalidArgument` if two of them would get the same ID; a
/// separator of one character that is in no ID always works.
pub fn cartesian_product(a: &Snapshot, b: &Snapshot, separator: &str) -> Result<Snapshot> {
    product(a, b, Product::Cartesian, separator)
}

/// Tensor (categorical) product: both coordinates adjacent.
pub fn tensor_product(a: &Snapshot, b: &Snapshot, separator: &str) -> Result<Snapshot> {
    product(a, b, Product::Tensor, separator)
}

/// Strong product: the union of the Cartesian and tensor products.
pub fn strong_product(a: &Snapshot, b: &Snapshot, separator: &str) -> Result<Snapshot> {
    product(a, b, Product::Strong, separator)
}

/// Lexicographic product: first coordinates adjacent, or equal with adjacent second ones.
pub fn lexicographic_product(a: &Snapshot, b: &Snapshot, separator: &str) -> Result<Snapshot> {
    product(a, b, Product::Lexicographic, separator)
}

/// Contracts `v` into `u`: `u` gains the edges of `v` (keeping the smaller weight on
/// collisions), `v` disappears, and an edge between them becomes a self-loop at `u` when
/// `self_loops`.
pub fn contracted_nodes(
    snapshot: &Snapshot,
    u: &str,
    v: &str,
    self_loops: bool,
) -> Result<Snapshot> {
    let g = snapshot.frozen();
    let (a, b) = (g.index(u)?, g.index(v)?);
    if a == b {
        return Err(Error::InvalidArgument(
            "cannot contract a node into itself".into(),
        ));
    }
    let map = |x: usize| if x == b { a } else { x };
    let mut edges: BTreeMap<(usize, usize), u64> = BTreeMap::new();
    for (x, y, w) in g.edge_list() {
        g.tick();
        let (p, q) = (map(x), map(y));
        if p == q && !self_loops && (x != y) {
            continue;
        }
        let k = if g.directed || p <= q { (p, q) } else { (q, p) };
        let e = edges.entry(k).or_insert(w);
        *e = (*e).min(w);
    }
    let ids: Vec<Arc<str>> = (0..g.n()).filter(|&x| x != b).map(|x| g.id(x)).collect();
    let edges: Edges = edges
        .into_iter()
        .map(|((p, q), w)| (g.id(p), g.id(q), w))
        .collect();
    new_snapshot(g.directed, &ids, &edges, "contracted nodes")
}

/// Quotient graph of a partition: one node per block, named by its smallest member, and an
/// edge between two blocks with the total weight (edge count if not `weighted`) of the edges
/// between them. `InvalidArgument` unless the blocks partition the nodes and none is empty (which
/// `is_partition` allows): an empty block has no member to name it. `Overflow` if a total exceeds
/// `u64::MAX`, the largest edge weight.
pub fn quotient_graph(
    snapshot: &Snapshot,
    blocks: &[Vec<&str>],
    weighted: bool,
) -> Result<Snapshot> {
    let g = snapshot.frozen();
    let mut block = vec![usize::MAX; g.n()];
    for (i, members) in blocks.iter().enumerate() {
        for id in members {
            let v = g.index(id)?;
            if block[v] != usize::MAX {
                return Err(Error::InvalidArgument(format!("{id:?} is in two blocks")));
            }
            block[v] = i;
        }
    }
    if let Some(i) = blocks.iter().position(Vec::is_empty) {
        return Err(Error::InvalidArgument(format!(
            "block {i} is empty: every block needs a member to name its node"
        )));
    }
    if block.contains(&usize::MAX) {
        return Err(Error::InvalidArgument(
            "the blocks must partition the nodes".into(),
        ));
    }
    let mut rep = vec![usize::MAX; blocks.len()];
    for v in 0..g.n() {
        if rep[block[v]] == usize::MAX {
            rep[block[v]] = v;
        }
    }
    let mut edges: BTreeMap<(usize, usize), u64> = BTreeMap::new();
    for (u, v, w) in g.edge_list() {
        g.tick();
        let (p, q) = (block[u], block[v]);
        if p == q {
            continue;
        }
        let k = if g.directed || p <= q { (p, q) } else { (q, p) };
        let total = edges.entry(k).or_insert(0);
        *total = total
            .checked_add(if weighted { w } else { 1 })
            .ok_or(Error::Overflow("quotient edge weight"))?;
    }
    let ids: Vec<Arc<str>> = rep.iter().map(|&v| g.id(v)).collect();
    let edges: Edges = edges
        .into_iter()
        .map(|((p, q), w)| (g.id(rep[p]), g.id(rep[q]), w))
        .collect();
    new_snapshot(g.directed, &ids, &edges, "quotient graph")
}

/// Renames nodes by `mapping` (unmapped nodes keep their IDs), keeping weights and attributes.
/// `InvalidArgument` if two nodes would get the same name, `NodeNotFound` if `mapping` names an
/// unknown node.
pub fn relabel_nodes(snapshot: &Snapshot, mapping: &HashMap<String, String>) -> Result<Snapshot> {
    let g = snapshot.frozen();
    known(&g, mapping)?;
    let names: Vec<Arc<str>> = g
        .ids
        .iter()
        .inspect(|_| g.tick())
        .map(|id| match mapping.get(&**id) {
            Some(new) => Arc::from(new.as_str()),
            None => id.clone(),
        })
        .collect();
    let mut seen = BTreeSet::new();
    for n in &names {
        g.tick();
        if !seen.insert(n.clone()) {
            return Err(Error::InvalidArgument(format!(
                "the relabeling maps two nodes to {n:?}"
            )));
        }
    }
    let attrs = Attributes::of(snapshot, &g);
    let nodes: Vec<AttrNode> = (0..g.n())
        .map(|v| (names[v].clone(), attrs.node(v)))
        .collect();
    let edges: Vec<AttrEdge> = g
        .edge_list()
        .into_iter()
        .map(|(u, v, w)| (names[u].clone(), names[v].clone(), w, attrs.edge(u, v)))
        .collect();
    attributed_snapshot(g.directed, &nodes, &edges, "relabel")
}

#[cfg(test)]
mod tests {
    use super::super::rng::Rng;
    use super::*;

    #[test]
    fn sizes_are_known_in_advance() {
        let mut rng = Rng::new(456);
        let mut random = |directed: bool, loops: bool| {
            let n = 1 + rng.below(6) as usize;
            let names: Vec<String> = (0..n).map(|i| i.to_string()).collect();
            let mut g = Graph::new(directed);
            g.add_nodes(names.iter().map(String::as_str)).unwrap();
            for u in 0..n {
                for v in if directed { 0 } else { u }..n {
                    if (u != v || loops) && rng.below(2) == 0 {
                        g.add_edge(&names[u], &names[v], 1).unwrap();
                    }
                }
            }
            g.commit("random")
        };
        let size = |made: Result<Snapshot>| made.unwrap().edge_count() as u128;
        for round in 0..200 {
            let (directed, loops) = (round % 2 == 0, round % 4 < 2);
            let (a, b) = (random(directed, loops), random(directed, loops));
            let (ga, gb) = (a.frozen(), b.frozen());
            assert_eq!(size(complement(&a)), complement_edges(&ga));
            for made in [compose(&a, &b), symmetric_difference(&a, &b)] {
                assert_eq!(made.unwrap().node_count(), nodes_union(&ga, &gb).unwrap());
            }
            assert_eq!(size(line_graph(&a, ",")), line_graph_edges(&ga));
            for kind in [
                Product::Cartesian,
                Product::Tensor,
                Product::Strong,
                Product::Lexicographic,
            ] {
                let made = size(product(&a, &b, kind, ","));
                assert_eq!(made, product_edges(&ga, &gb, kind), "{round}");
            }
        }
    }
}
