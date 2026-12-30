//! The read interface the evaluator uses, implemented by the content of a version or a workspace
//! ([`StateView`]) and by the store of a statement that changes a workspace
//! ([`super::store::Store`]).

use std::cell::{Cell, OnceCell};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use super::syntax::Dir;
use crate::adjacency::Neighbors;
use crate::algorithms::frozen::{Frozen, Rows};
use crate::attrs::Attrs;
use crate::cancel::Ticker;
use crate::graph::{Graph, GraphState, Snapshot};
use crate::lookup::{Kind, Types, Values};
use crate::symbols::NamesView;
use crate::version::Lineage;

/// A neighbor of a node, and the edge to it.
pub(crate) type Neighbor = (u32, (u32, u32));

/// Neighbors of a node in ID order.
pub(crate) type Walk<'a> = Box<dyn Iterator<Item = Neighbor> + 'a>;

/// The nodes that a number of relationships between those given lead to from `starts`, each once: `arcs` calls the
/// function that it gets for each node that one relationship leads to, and can end the search. (One within the
/// least number counts as well, and a relationship may be taken twice: no match is lost.)
pub(crate) fn reached<E>(
    starts: Vec<u32>,
    (min, max): (u64, Option<u64>),
    mut arcs: impl FnMut(u32, &mut dyn FnMut(u32)) -> Result<(), E>,
) -> Result<Vec<u32>, E> {
    let mut seen = HashSet::new();
    let mut out: Vec<u32> = Vec::new();
    if min == 0 {
        out.extend(starts.iter().filter(|v| seen.insert(**v)));
    }
    let mut level = starts;
    let mut hops = 0;
    while !level.is_empty() && max.is_none_or(|max| hops < max) {
        hops += 1;
        let mut next = Vec::new();
        for v in level {
            arcs(v, &mut |u| {
                if seen.insert(u) {
                    next.push(u);
                }
            })?;
        }
        out.extend(&next);
        level = next;
    }
    Ok(out)
}

/// What a statement starts over with, after it has read too much for want of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lack {
    /// The dense adjacency (see [`StateView`]).
    Adjacency,
    /// The index of the types of relationships.
    Types,
}

/// A graph as the evaluator reads it. Nodes are numbered (`u32`); an edge is `(tail, head)`,
/// an undirected edge with the endpoint first in ID order. Every enumeration follows the ID
/// order, which makes results deterministic.
pub(crate) trait GraphView {
    type Nodes<'a>: Iterator<Item = u32>
    where
        Self: 'a;

    /// The nodes in ID order.
    fn nodes(&self) -> Self::Nodes<'_>;
    fn node_count(&self) -> usize;
    /// The number of the node `id`, if there is one.
    fn find(&self, id: &str) -> Option<u32>;
    /// The index of `kind`, if the statement has it. It names nodes by numbers of its own, for
    /// [`GraphView::indexed`].
    fn index(&self, _: &Kind) -> Option<&Values> {
        None
    }
    /// The index of the types of relationships, likewise.
    fn types(&self) -> Option<&Types> {
        None
    }
    /// The number of a node that an index names.
    fn indexed(&self, entry: u32) -> u32 {
        entry
    }
    /// The reverse: the number that an index has for the node `v`.
    fn entry(&self, v: u32) -> u32 {
        v
    }
    /// Notes that a statement tries so many nodes and relationships because it has no index of types.
    fn note_untyped(&self, _: usize) {}
    fn is_directed(&self) -> bool;
    /// Number of logical edges (a bound for variable-length patterns).
    fn edge_count(&self) -> usize;
    /// Neighbors of `v` along `dir` as `(next node, edge)`, in neighbor ID order (on a directed
    /// graph, `Both` merges the outgoing and incoming arcs, the outgoing one first for
    /// antiparallel arcs, and lists a self-loop once).
    fn neighbors(&self, v: u32, dir: Dir) -> Vec<Neighbor> {
        self.walk(v, dir).collect()
    }
    /// [`GraphView::neighbors`] one by one: what is not asked for costs nothing.
    fn walk(&self, v: u32, dir: Dir) -> Walk<'_>;
    /// The edge from `tail` to `head` (undirected: between them), if there is one, as
    /// [`GraphView::walk`] gives it: `(tail, head)` in a directed graph, and in every view of an
    /// undirected one the end with the smaller ID first, whichever comes first here. What tells whether
    /// an edge is used or bound already compares these pairs.
    fn edge_between(&self, tail: u32, head: u32) -> Option<(u32, u32)>;
    /// The edges by which [`GraphView::neighbors`] reaches `b` from `a`, in the same order.
    fn between(&self, a: u32, b: u32, dir: Dir) -> [Option<(u32, u32)>; 2] {
        match dir {
            Dir::Out => [self.edge_between(a, b), None],
            Dir::In => [self.edge_between(b, a), None],
            Dir::Both => {
                let out = self.edge_between(a, b);
                [out, self.edge_between(b, a).filter(|e| out != Some(*e))]
            }
        }
    }
    fn node_attrs(&self, v: u32) -> Option<&Attrs>;
    fn edge_attrs(&self, tail: u32, head: u32) -> Option<&Attrs>;
    /// The weight of an existing edge.
    fn weight(&self, tail: u32, head: u32) -> u64;
    fn id(&self, v: u32) -> &Arc<str>;
    fn out_degree(&self, v: u32) -> usize;
    fn in_degree(&self, v: u32) -> usize;
    /// Neighbors (in plus out if directed).
    #[inline]
    fn degree(&self, v: u32) -> usize {
        if self.is_directed() {
            self.out_degree(v) + self.in_degree(v)
        } else {
            self.out_degree(v)
        }
    }
    /// How many neighbors `v` has along `dir`. (`Both` counts one twice that is on both sides.)
    fn degree_along(&self, v: u32, dir: Dir) -> usize {
        match dir {
            Dir::Out => self.out_degree(v),
            Dir::In => self.in_degree(v),
            Dir::Both => self.degree(v),
        }
    }
    /// The ID order of two nodes.
    fn node_order(&self, a: u32, b: u32) -> Ordering;
    /// Whether the statement has read so much this way that it should start over on another view, and
    /// what that has to have.
    fn exhausted(&self) -> Option<Lack> {
        None
    }
    /// Exhausts the view, if it is one that can be: the statement is sure to follow the relationships
    /// of every node.
    fn give_up(&self) {}
}

/// The content of a version read by node handles, as [`StateView`] and
/// [`HandleView`](super::standing::view::HandleView) do. (They list nodes and neighbors in orders of their
/// own, and only the first one counts what it reads.)
#[derive(Clone, Copy)]
pub(super) struct ByHandle<'a> {
    pub(super) state: &'a GraphState,
    pub(super) names: &'a NamesView,
    pub(super) directed: bool,
}

impl<'a> ByHandle<'a> {
    /// The storage key of an edge (undirected: the smaller handle first).
    #[inline]
    pub(super) fn key(self, a: u32, b: u32) -> (u32, u32) {
        if self.directed || a <= b {
            (a, b)
        } else {
            (b, a)
        }
    }

    /// The outgoing or incoming arcs of `v` (undirected: all of them).
    #[inline]
    pub(super) fn arcs(self, v: u32, incoming: bool) -> Neighbors<'a> {
        if incoming && self.directed {
            self.state.inc(v)
        } else {
            self.state.out(v)
        }
    }

    /// The weight of the edge `(tail, head)` (either orientation if undirected), if it exists.
    #[inline]
    pub(super) fn weight(self, tail: u32, head: u32) -> Option<u64> {
        self.state.edge_weight(tail, head, self.names)
    }

    #[inline]
    pub(super) fn node_attrs(self, v: u32) -> Option<&'a Attrs> {
        self.state.node_attr_map(v).map(|a| &**a)
    }

    #[inline]
    pub(super) fn edge_attrs(self, tail: u32, head: u32) -> Option<&'a Attrs> {
        self.state.edge_attr_map(self.key(tail, head)).map(|a| &**a)
    }
}

/// The content of a version, or of a workspace as a statement finds it, read in one of two ways.
///
/// *By node handles*, the view reads the persistent state as it is. That needs no preparation,
/// so what a statement costs depends on what it reads, but following a relationship takes
/// several steps through the state. The *dense adjacency* is several times faster to traverse,
/// and takes a pass over the whole graph to build. (A snapshot keeps it.)
///
/// A statement starts by handles unless the dense adjacency is there, or is sure to pay off. When
/// it has read as many adjacency lists as make up for building it, the view is exhausted: the
/// statement starts over on the dense adjacency, and costs at most about twice as much as it would
/// have in the better layout. The results are the same, as nodes are in ID order in both.
///
/// The same goes for the index of types, if few rows are wanted: a search that finds them soon has no
/// use for it, and one that has tried as many nodes and relationships in vain as it takes to make the
/// index starts over with it.
pub(crate) struct StateView {
    pub(crate) state: GraphState,
    lineage: Arc<Lineage>,
    names: NamesView,
    layout: Layout,
    /// How many nodes and relationships have been tried for want of an index of types.
    untyped: Cell<u64>,
}

enum Layout {
    /// Node `i` is the `i`-th ID.
    Dense(Frozen),
    /// A node is its handle.
    Handles(Handles),
}

struct Handles {
    /// The places of the handles in ID order, if the lineage knows them.
    ranks: Option<Arc<[u32]>>,
    /// The nodes in ID order, if the lineage does not keep the order for them.
    order: OnceCell<Vec<u32>>,
    /// How many adjacency lists have been read, and how many may be.
    read: Cell<u64>,
    limit: u64,
    /// Whether the order of the nodes comes from the lineage, and may stay there.
    keep: bool,
}

/// Reading an adjacency list by handle costs as much more than reading it from the dense adjacency
/// as building this many nodes and edges of the latter.
const ELEMENTS_PER_LIST: usize = 16;

impl StateView {
    /// The version `s` with the indexes of `kinds`: by its dense adjacency if it has that by now,
    /// if `dense` says so, or if statements have read more of it by handles than building it
    /// costs.
    pub(crate) fn of_version(s: &Snapshot, kinds: &[Kind], dense: bool) -> StateView {
        let state = s.with_lookups(kinds);
        let lineage = s.inner.lineage.clone();
        let limit = Self::limit(&state).saturating_sub(s.lists_read());
        let layout = match s.frozen_if_built() {
            Some(g) => Layout::Dense(g),
            None if dense || limit == 0 => Layout::Dense(s.frozen()),
            None => Layout::handles(&state, &lineage, limit),
        };
        StateView {
            names: lineage.symbols.view(),
            state,
            lineage,
            layout,
            untyped: Cell::new(0),
        }
    }

    /// [`StateView::of_version`] for whoever only asks how a statement is answered: it reads what the
    /// version has, and builds the rest for itself, so that no later statement finds it.
    pub(crate) fn apart(s: &Snapshot, kinds: &[Kind], dense: bool) -> StateView {
        let state = s.with_own_lookups(kinds);
        let lineage = s.inner.lineage.clone();
        let names = lineage.symbols.view();
        let layout = match s.frozen_if_built() {
            Some(g) => Layout::Dense(g),
            None if dense => {
                let order = state.sorted_by(state.ranks(&lineage.symbols, false), &names);
                let rows = Rows::build_ordered(&state, &lineage, order);
                Layout::Dense(Frozen::from(Arc::new(rows)))
            }
            None => match Layout::handles(&state, &lineage, Self::limit(&state)) {
                Layout::Handles(handles) => Layout::Handles(Handles {
                    keep: false,
                    ..handles
                }),
                dense => dense,
            },
        };
        StateView {
            state,
            lineage,
            names,
            layout,
            untyped: Cell::new(0),
        }
    }

    /// The workspace `g` with the indexes of `kinds`.
    pub(crate) fn of_workspace(g: &mut Graph, kinds: &[Kind], dense: bool) -> StateView {
        let state = g.with_lookups(kinds);
        let lineage = g.lineage.clone();
        let layout = if dense {
            Layout::Dense(Frozen::from(Arc::new(Rows::build_state(&state, &lineage))))
        } else {
            Layout::handles(&state, &lineage, Self::limit(&state))
        };
        StateView {
            names: lineage.symbols.view(),
            state,
            lineage,
            layout,
            untyped: Cell::new(0),
        }
    }

    fn limit(state: &GraphState) -> u64 {
        #[cfg(test)]
        if let Some(limit) = super::seek::probes::LIMIT.get() {
            return limit;
        }
        ((state.node_count() + state.edge_count) / ELEMENTS_PER_LIST) as u64 + 64
    }

    /// How many nodes and relationships may be tried before the index of types would have paid: to make
    /// it takes about as long as to go through all nodes and both ends of all relationships.
    pub(crate) fn untyped_limit(state: &GraphState) -> u64 {
        #[cfg(test)]
        if let Some(limit) = super::seek::probes::LIMIT.get() {
            return limit;
        }
        (state.node_count() + 2 * state.edge_count) as u64
    }

    /// Tells the lineage what was tried for want of an index of types, for the statements after this one.
    pub(crate) fn tell_untyped(&self) {
        self.lineage.note_untyped(self.untyped.take());
    }

    /// The adjacency lists read by handles.
    pub(crate) fn lists_read(&self) -> u64 {
        match &self.layout {
            Layout::Dense(_) => 0,
            Layout::Handles(h) => h.read.get(),
        }
    }

    pub(crate) fn directed(&self) -> bool {
        self.lineage.directed
    }

    pub(crate) fn multigraph(&self) -> bool {
        self.lineage.multi
    }

    /// One past the largest number of a node.
    pub(crate) fn end(&self) -> usize {
        match &self.layout {
            Layout::Dense(g) => g.n(),
            Layout::Handles(_) => self.state.bound,
        }
    }

    pub(crate) fn contains(&self, v: u32) -> bool {
        match &self.layout {
            Layout::Dense(g) => (v as usize) < g.n(),
            Layout::Handles(_) => self.state.contains(v),
        }
    }

    #[inline]
    fn by_handle(&self) -> ByHandle<'_> {
        ByHandle {
            state: &self.state,
            names: &self.names,
            directed: self.lineage.directed,
        }
    }

    /// The handle of node `v`.
    #[inline]
    pub(crate) fn handle(&self, v: u32) -> u32 {
        match &self.layout {
            Layout::Dense(g) => g.handles[v as usize],
            Layout::Handles(_) => v,
        }
    }

    /// The external ID of a handle.
    pub(crate) fn name(&self, handle: u32) -> &str {
        self.names.get(handle)
    }

    /// The nodes at the other ends of the outgoing or incoming edges of `v` (undirected: of all of
    /// them), in ID order.
    pub(crate) fn list(&self, v: u32, incoming: bool) -> Vec<u32> {
        match &self.layout {
            Layout::Dense(g) if incoming => g.inc(v as usize).to_vec(),
            Layout::Dense(g) => g.out(v as usize).to_vec(),
            Layout::Handles(h) => {
                h.count(1);
                #[cfg(test)]
                super::seek::probes::count_read(self.length(v, incoming));
                let list = self.by_handle().arcs(v, incoming);
                list.iter().map(|a| a.node).collect()
            }
        }
    }

    /// The weight of the edge `(tail, head)` (either orientation if undirected), if it exists.
    #[inline]
    pub(crate) fn edge_weight(&self, tail: u32, head: u32) -> Option<u64> {
        match &self.layout {
            Layout::Dense(g) => g.weight(tail as usize, head as usize),
            Layout::Handles(_) => self.by_handle().weight(tail, head),
        }
    }

    /// The edge between `v` and its neighbor `n` in an undirected graph.
    #[inline]
    fn undirected(&self, v: u32, n: u32) -> (u32, u32) {
        if self.node_order(v, n) == Ordering::Greater {
            (n, v)
        } else {
            (v, n)
        }
    }

    fn length(&self, v: u32, incoming: bool) -> usize {
        match &self.layout {
            Layout::Dense(g) if incoming => g.inc(v as usize).len(),
            Layout::Dense(g) => g.out(v as usize).len(),
            Layout::Handles(_) => self.by_handle().arcs(v, incoming).len(),
        }
    }
}

impl Layout {
    fn handles(state: &GraphState, lineage: &Lineage, limit: u64) -> Layout {
        Layout::Handles(Handles {
            ranks: state.ranks(&lineage.symbols, false),
            order: OnceCell::new(),
            read: Cell::new(0),
            limit,
            keep: true,
        })
    }
}

impl Handles {
    #[inline]
    fn count(&self, lists: u64) {
        self.read.set(self.read.get() + lists);
    }
}

/// Neighbors of `v` along a direction, given its lists in that order (see
/// [`GraphView::neighbors`]).
pub(super) fn merged<'l>(
    v: u32,
    outs: impl Iterator<Item = u32> + 'l,
    ins: impl Iterator<Item = u32> + 'l,
    order: impl Fn(u32, u32) -> Ordering + 'l,
) -> impl Iterator<Item = Neighbor> + 'l {
    let (mut outs, mut ins) = (outs.peekable(), ins.filter(move |&i| i != v).peekable());
    std::iter::from_fn(move || match (outs.peek(), ins.peek()) {
        (Some(&o), next) if next.is_none_or(|&i| order(o, i) != Ordering::Greater) => {
            outs.next();
            Some((o, (v, o)))
        }
        _ => ins.next().map(|i| (i, (i, v))),
    })
}

/// The nodes of a [`StateView`] in ID order.
pub(crate) enum Nodes<'a> {
    Numbers(Range<u32>),
    Handles(std::iter::Copied<std::slice::Iter<'a, u32>>),
    Ordered(Ordered<'a>),
}

/// The nodes of a version among the handles that its lineage has in ID order.
pub(crate) struct Ordered<'a> {
    state: &'a GraphState,
    order: Arc<[u32]>,
    at: usize,
    /// The handles that `order` lacks, with their places in it.
    late: std::iter::Peekable<std::vec::IntoIter<(usize, u32)>>,
    ticker: Ticker,
}

impl Iterator for Ordered<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        loop {
            self.ticker.tick();
            let v = match self.late.next_if(|&(place, _)| place <= self.at) {
                Some((_, v)) => v,
                None => {
                    let v = *self.order.get(self.at)?;
                    self.at += 1;
                    v
                }
            };
            if self.state.contains(v) {
                return Some(v);
            }
        }
    }
}

impl Iterator for Nodes<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        match self {
            Nodes::Numbers(nodes) => nodes.next(),
            Nodes::Handles(nodes) => nodes.next(),
            Nodes::Ordered(nodes) => nodes.next(),
        }
    }
}

impl GraphView for StateView {
    type Nodes<'b>
        = Nodes<'b>
    where
        Self: 'b;

    fn nodes(&self) -> Nodes<'_> {
        match &self.layout {
            Layout::Dense(g) => Nodes::Numbers(0..g.n() as u32),
            // (Whoever leaves nothing behind sorts for itself.)
            Layout::Handles(h) if h.keep && self.state.is_dense() => {
                let (order, late) = self.lineage.symbols.ordered(self.state.bound);
                Nodes::Ordered(Ordered {
                    state: &self.state,
                    order,
                    at: 0,
                    late: late.into_iter().peekable(),
                    ticker: Ticker::new(),
                })
            }
            Layout::Handles(h) => {
                let order = h.order.get_or_init(|| {
                    // Sorting costs less than the dense adjacency, but not nothing.
                    h.count((self.state.node_count() / 4 / ELEMENTS_PER_LIST) as u64);
                    let ranks = self.state.ranks(&self.lineage.symbols, false);
                    self.state.sorted_by(ranks, &self.names)
                });
                Nodes::Handles(order.iter().copied())
            }
        }
    }

    #[inline]
    fn node_count(&self) -> usize {
        self.state.node_count()
    }

    fn find(&self, id: &str) -> Option<u32> {
        match &self.layout {
            Layout::Dense(g) => g.find(id).map(|v| v as u32),
            Layout::Handles(_) => self.state.find(&self.lineage.symbols, id),
        }
    }

    fn index(&self, kind: &Kind) -> Option<&Values> {
        self.state.lookups.values(kind)
    }

    fn types(&self) -> Option<&Types> {
        self.state.lookups.types()
    }

    fn note_untyped(&self, tried: usize) {
        self.untyped.set(self.untyped.get() + tried as u64);
    }

    #[inline]
    fn indexed(&self, entry: u32) -> u32 {
        match &self.layout {
            Layout::Dense(g) => g.number(entry),
            Layout::Handles(_) => entry,
        }
    }

    #[inline]
    fn entry(&self, v: u32) -> u32 {
        self.handle(v)
    }

    fn is_directed(&self) -> bool {
        self.lineage.directed
    }

    #[inline]
    fn edge_count(&self) -> usize {
        self.state.edge_count
    }

    fn walk(&self, v: u32, dir: Dir) -> Walk<'_> {
        let walk: Walk<'_> = match &self.layout {
            Layout::Dense(g) => {
                let (outs, ins) = (g.out(v as usize).iter(), g.inc(v as usize).iter());
                match dir {
                    _ if !g.directed => Box::new(outs.map(move |&n| (n, (v.min(n), v.max(n))))),
                    Dir::Out => Box::new(outs.map(move |&n| (n, (v, n)))),
                    Dir::In => Box::new(ins.map(move |&n| (n, (n, v)))),
                    Dir::Both => {
                        let (outs, ins) = (outs.copied(), ins.copied());
                        Box::new(merged(v, outs, ins, |a, b| a.cmp(&b)))
                    }
                }
            }
            Layout::Handles(h) => {
                h.count(1);
                let outs = self.state.out(v).iter().map(|a| a.node);
                match dir {
                    _ if !self.lineage.directed => {
                        Box::new(outs.map(move |n| (n, self.undirected(v, n))))
                    }
                    Dir::Out => Box::new(outs.map(move |n| (n, (v, n)))),
                    Dir::In => {
                        let ins = self.state.inc(v).iter();
                        Box::new(ins.map(move |a| (a.node, (a.node, v))))
                    }
                    Dir::Both => {
                        h.count(1);
                        let ins = self.state.inc(v).iter().map(|a| a.node);
                        Box::new(merged(v, outs, ins, |a, b| self.node_order(a, b)))
                    }
                }
            }
        };
        #[cfg(test)]
        let walk = Box::new(walk.inspect(|_| super::seek::probes::count_read(1)));
        walk
    }

    fn edge_between(&self, tail: u32, head: u32) -> Option<(u32, u32)> {
        if let Layout::Handles(h) = &self.layout {
            h.count(1);
        }
        self.edge_weight(tail, head)?;
        Some(match self.lineage.directed {
            true => (tail, head),
            false => self.undirected(tail, head),
        })
    }

    #[inline]
    fn node_attrs(&self, v: u32) -> Option<&Attrs> {
        self.by_handle().node_attrs(self.handle(v))
    }

    #[inline]
    fn edge_attrs(&self, tail: u32, head: u32) -> Option<&Attrs> {
        let (tail, head) = (self.handle(tail), self.handle(head));
        self.by_handle().edge_attrs(tail, head)
    }

    #[inline]
    fn weight(&self, tail: u32, head: u32) -> u64 {
        self.edge_weight(tail, head).expect("a bound edge exists")
    }

    #[inline]
    fn id(&self, v: u32) -> &Arc<str> {
        match &self.layout {
            Layout::Dense(g) => &g.ids[v as usize],
            Layout::Handles(_) => self.names.arc_ref(v),
        }
    }

    #[inline]
    fn out_degree(&self, v: u32) -> usize {
        self.length(v, false)
    }

    #[inline]
    fn in_degree(&self, v: u32) -> usize {
        self.length(v, true)
    }

    #[inline]
    fn node_order(&self, a: u32, b: u32) -> Ordering {
        match &self.layout {
            Layout::Dense(_) => a.cmp(&b),
            Layout::Handles(h) => match &h.ranks {
                Some(ranks) => ranks[a as usize].cmp(&ranks[b as usize]),
                None => self.names.get(a).cmp(self.names.get(b)),
            },
        }
    }

    #[inline]
    fn exhausted(&self) -> Option<Lack> {
        let untyped = self.untyped.get();
        if untyped > 0 && untyped > Self::untyped_limit(&self.state) {
            return Some(Lack::Types);
        }
        match &self.layout {
            Layout::Handles(h) if h.read.get() > h.limit => Some(Lack::Adjacency),
            _ => None,
        }
    }

    fn give_up(&self) {
        #[cfg(test)]
        if super::seek::probes::DENSE.get() == Some(false) {
            return;
        }
        if let Layout::Handles(h) = &self.layout {
            h.read.set(h.read.get().max(h.limit.saturating_add(1)));
        }
    }
}
