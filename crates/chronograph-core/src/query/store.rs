//! The working copy of a workspace while a statement runs: the workspace as it was at the start
//! of the statement (a [`StateView`]) plus the changes the statement has made so far, read through
//! [`GraphView`] like a snapshot, and applied to the workspace only after the whole statement
//! succeeded ([`Store::apply`]).
//!
//! Nodes of the workspace keep the numbers of the view; created nodes are numbered after them in
//! creation order. Created and deleted elements and changed attributes live in maps beside the
//! view, and the edges that the view lacks in per-node adjacency lists sorted by ID, so every
//! enumeration stays in ID order. The indexes of the workspace follow the changes of attributes,
//! so that a lookup finds what the clauses before it wrote.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::BuildHasherDefault;
use std::sync::Arc;

use super::UpdateCounters;
use super::exec::Reading;
use super::syntax::Dir;
use super::value::NameHasher;
use super::view::{GraphView, Lack, StateView, Walk, merged};
use crate::attrs::{Attrs, Value};
use crate::cancel::{self, Ticker, poll_by};
use crate::error::{Error, Result};
use crate::graph::Graph;
use crate::lookup::{Kind, Lookups, Place, Types, Values};
use crate::multi::{fresh_key, record};

/// The weight and attributes of an edge the statement created or changed (for a multigraph,
/// the projected edge: its smallest parallel weight and its parallel-edge records).
#[derive(Clone, Debug)]
pub(crate) struct EdgeState {
    pub(crate) weight: u64,
    pub(crate) attrs: Arc<Attrs>,
}

/// An edge attribute to write: `(u, v, key, value)`.
type EdgeAttrWrite = (Arc<str>, Arc<str>, Arc<str>, Value);

/// A parallel edge created by the statement (multigraphs).
struct ParallelEdge {
    pair: (u32, u32),
    key: Arc<str>,
    weight: u64,
    attrs: Arc<Attrs>,
}

/// Maps keyed by node numbers, hashed with the cheap FNV-1a hasher of the slot maps (the store
/// looks them up for every node and edge a statement reads; iteration order never matters).
type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<NameHasher>>;

pub(crate) struct Store {
    base: StateView,
    /// The number of the first created node.
    base_n: u32,
    /// The indexes that the statement uses, with the changes so far. They name the nodes of the
    /// workspace by their handles and the created ones by the numbers from the workspace's handle
    /// bound on.
    lookups: Lookups,
    new_ids: Vec<Arc<str>>,
    /// Created nodes by ID: their enumeration order.
    new_order: BTreeMap<Arc<str>, u32>,
    /// Attributes of created nodes and changed attributes of others; `None` once deleted.
    nodes: FastMap<u32, Option<Arc<Attrs>>>,
    /// Created and changed edges by key; `None` for an edge of the view that was deleted.
    edges: FastMap<(u32, u32), Option<EdgeState>>,
    /// Neighbors (ID order) through edges the view lacks: outgoing, or incident if undirected.
    extra_out: FastMap<u32, Vec<u32>>,
    /// Incoming neighbors through edges the view lacks (directed graphs).
    extra_in: FastMap<u32, Vec<u32>>,
    /// How many of the edges that the view has at a node are deleted: outgoing (`false`, incident if
    /// undirected) and incoming ones (`true`, directed graphs).
    missing: FastMap<(u32, bool), usize>,
    /// Projected edges of the view whose parallel edges were all deleted (multigraphs).
    cleared: BTreeSet<(u32, u32)>,
    parallel: Vec<ParallelEdge>,
    edge_count: usize,
    /// The number of deletions so far, and for each edge that was deleted the number at its last
    /// deletion: the key names another edge once it is created again. (A node number never does.)
    deletions: u64,
    deleted_edges: FastMap<(u32, u32), u64>,
    /// The next candidate for a generated node ID.
    next_id: u64,
    pub(crate) counters: UpdateCounters,
}

impl Store {
    /// The workspace `graph`, read as `reading` says.
    pub(crate) fn new(graph: &mut Graph, reading: &Reading) -> Store {
        let kinds = &reading.kinds;
        let base = StateView::of_workspace(graph, kinds, reading.dense);
        Store {
            base_n: base.end() as u32,
            lookups: base.state.lookups.only(kinds),
            new_ids: Vec::new(),
            new_order: BTreeMap::new(),
            nodes: FastMap::default(),
            edges: FastMap::default(),
            extra_out: FastMap::default(),
            extra_in: FastMap::default(),
            missing: FastMap::default(),
            cleared: BTreeSet::new(),
            parallel: Vec::new(),
            edge_count: base.state.edge_count,
            deletions: 0,
            deleted_edges: FastMap::default(),
            next_id: base.state.node_count() as u64,
            counters: UpdateCounters::default(),
            base,
        }
    }

    /// See [`StateView::tell_untyped`].
    pub(crate) fn tell_untyped(&self) {
        self.base.tell_untyped();
    }

    pub(crate) fn multigraph(&self) -> bool {
        self.base.multigraph()
    }

    pub(crate) fn node_alive(&self, v: u32) -> bool {
        match self.nodes.get(&v) {
            Some(state) => state.is_some(),
            None => v < self.base_n && self.base.contains(v),
        }
    }

    /// The external ID of a node by its number in the indexes.
    fn entry_name(&self, entry: u32) -> &str {
        match (entry as usize).checked_sub(self.base.state.bound) {
            None => self.base.name(entry),
            Some(i) => &self.new_ids[i],
        }
    }

    /// Lets the indexes follow a change of the attributes of node `v`.
    fn reindex(&mut self, v: u32, new: Option<&Attrs>) {
        if self.lookups.is_empty() {
            return;
        }
        let mut lookups = std::mem::take(&mut self.lookups);
        lookups.change(
            Place::Node(self.entry(v)),
            self.node_attrs(v),
            new,
            &|a, b| self.entry_name(a).cmp(self.entry_name(b)),
        );
        self.lookups = lookups;
    }

    /// Lets the indexes follow a change of the attributes of the edge `key` of a simple graph.
    fn reindex_edge(&mut self, key: (u32, u32), new: Option<&Attrs>) {
        if !self.lookups.of_edges() {
            return;
        }
        let mut lookups = std::mem::take(&mut self.lookups);
        // (The attributes of an undirected edge have the smaller handle first.)
        let (a, b) = (self.entry(key.0), self.entry(key.1));
        let edge = match self.base.directed() || a <= b {
            true => Place::Edge(a, b),
            false => Place::Edge(b, a),
        };
        let old = self.edge_alive(key).then(|| self.edge_attrs(key.0, key.1));
        lookups.change(edge, old.flatten(), new, &|a, b| {
            self.entry_name(a).cmp(self.entry_name(b))
        });
        self.lookups = lookups;
    }

    /// The key of the edge from `tail` to `head`: the pair itself if directed, otherwise the
    /// endpoints in ID order.
    pub(crate) fn key(&self, tail: u32, head: u32) -> (u32, u32) {
        if self.base.directed() || self.node_order(tail, head) != Ordering::Greater {
            (tail, head)
        } else {
            (head, tail)
        }
    }

    fn in_base(&self, (a, b): (u32, u32)) -> bool {
        a < self.base_n && b < self.base_n && self.base.edge_weight(a, b).is_some()
    }

    pub(crate) fn edge_alive(&self, key: (u32, u32)) -> bool {
        match self.edges.get(&key) {
            Some(state) => state.is_some(),
            None => self.in_base(key),
        }
    }

    /// How many elements the statement has deleted so far: a point in time for
    /// [`Store::edge_deleted_since`].
    pub(crate) fn deletions(&self) -> u64 {
        self.deletions
    }

    /// Whether the edge that `key` named when there were `since` deletions is no longer there,
    /// even if there is another one between the same nodes.
    pub(crate) fn edge_deleted_since(&self, key: (u32, u32), since: u64) -> bool {
        self.deleted_edges.get(&key).is_some_and(|&at| at > since)
    }

    /// Live neighbors of `v` in ID order: outgoing (incident if undirected) or incoming.
    fn adjacency(&self, v: u32, incoming: bool) -> Vec<u32> {
        let mut from_base = Vec::new();
        if v < self.base_n {
            from_base = self.base.list(v, incoming);
            if !self.edges.is_empty() {
                from_base.retain(|&n| {
                    let key = if incoming {
                        self.key(n, v)
                    } else {
                        self.key(v, n)
                    };
                    !matches!(self.edges.get(&key), Some(None))
                });
            }
        }
        let extra = if incoming {
            self.extra_in.get(&v)
        } else {
            self.extra_out.get(&v)
        };
        let Some(extra) = extra.filter(|e| !e.is_empty()) else {
            return from_base;
        };
        let mut out = Vec::with_capacity(from_base.len() + extra.len());
        let (mut i, mut j) = (0, 0);
        while i < from_base.len() || j < extra.len() {
            if j == extra.len()
                || (i < from_base.len()
                    && self.node_order(from_base[i], extra[j]) != Ordering::Greater)
            {
                out.push(from_base[i]);
                i += 1;
            } else {
                out.push(extra[j]);
                j += 1;
            }
        }
        out
    }

    /// The length of [`Store::adjacency`].
    fn length(&self, v: u32, incoming: bool) -> usize {
        let extra = match incoming {
            true => &self.extra_in,
            false => &self.extra_out,
        };
        let extra = extra.get(&v).map_or(0, Vec::len);
        if v >= self.base_n {
            return extra;
        }
        let base = match incoming {
            true => self.base.in_degree(v),
            false => self.base.out_degree(v),
        };
        base - self.missing.get(&(v, incoming)).map_or(0, |&n| n) + extra
    }

    /// Notes that an edge of the view is deleted, or there again.
    fn miss(&mut self, (tail, head): (u32, u32), deleted: bool) {
        let directed = self.base.directed();
        let ends = [(tail, false), (head, directed)];
        for end in &ends[..1 + usize::from(directed || tail != head)] {
            let missing = self.missing.entry(*end).or_default();
            match deleted {
                true => *missing += 1,
                false => *missing -= 1,
            }
        }
    }

    /// Inserts `n` into the extra adjacency list `list` of some node (ID order).
    fn insert_sorted(&self, list: &mut Vec<u32>, n: u32) {
        let at = list.partition_point(|&x| self.node_order(x, n) == Ordering::Less);
        list.insert(at, n);
    }

    fn link_extra(&mut self, (tail, head): (u32, u32)) {
        let mut out = self.extra_out.remove(&tail).unwrap_or_default();
        self.insert_sorted(&mut out, head);
        self.extra_out.insert(tail, out);
        let (owner, n, incoming) = if self.base.directed() {
            (head, tail, true)
        } else if tail != head {
            (head, tail, false)
        } else {
            return;
        };
        let map = if incoming {
            &mut self.extra_in
        } else {
            &mut self.extra_out
        };
        let mut list = map.remove(&owner).unwrap_or_default();
        self.insert_sorted(&mut list, n);
        let map = if incoming {
            &mut self.extra_in
        } else {
            &mut self.extra_out
        };
        map.insert(owner, list);
    }

    fn unlink_extra(&mut self, (tail, head): (u32, u32)) {
        let drop_one = |list: Option<&mut Vec<u32>>, n: u32| {
            if let Some(list) = list
                && let Some(at) = list.iter().position(|&x| x == n)
            {
                list.remove(at);
            }
        };
        drop_one(self.extra_out.get_mut(&tail), head);
        if self.base.directed() {
            drop_one(self.extra_in.get_mut(&head), tail);
        } else if tail != head {
            drop_one(self.extra_out.get_mut(&head), tail);
        }
    }

    /// Whether `id` names a node of the workspace at the start of the statement or one the
    /// statement created (generated IDs are never reused within a statement).
    fn id_taken(&self, id: &str) -> bool {
        self.new_order.contains_key(id) || self.base.find(id).is_some()
    }

    /// The ID of the next created node: the decimal number counting up from the number of nodes
    /// at the start of the statement, skipping taken IDs.
    fn fresh_id(&mut self) -> Arc<str> {
        loop {
            let id = self.next_id.to_string();
            self.next_id += 1;
            if !self.id_taken(&id) {
                return id.into();
            }
        }
    }

    /// Creates a node with `attrs` and returns its number.
    pub(crate) fn create_node(&mut self, attrs: Attrs) -> Result<u32> {
        let v = u32::try_from(self.base_n as usize + self.new_ids.len())
            .ok()
            .filter(|&v| v < u32::MAX - 1)
            .ok_or(Error::CapacityExceeded)?;
        let id = self.fresh_id();
        self.new_ids.push(id.clone());
        self.new_order.insert(id, v);
        self.reindex(v, Some(&attrs));
        self.nodes.insert(v, Some(Arc::new(attrs)));
        self.counters.nodes_created += 1;
        Ok(v)
    }

    /// Creates an edge from `tail` to `head` (in a multigraph, a parallel edge) and returns its
    /// key. `EdgeExists` if a simple graph already has the edge.
    pub(crate) fn create_edge(
        &mut self,
        tail: u32,
        head: u32,
        weight: u64,
        attrs: Attrs,
    ) -> Result<(u32, u32)> {
        let key = self.key(tail, head);
        let alive = self.edge_alive(key);
        let attrs = Arc::new(attrs);
        let state = if self.multigraph() {
            // The records of the pair are copied from the workspace once per statement, then
            // extended in place.
            let mut pair = match self.edges.remove(&key).flatten() {
                Some(pair) => pair,
                None if alive => EdgeState {
                    weight: self.weight(key.0, key.1),
                    attrs: Arc::new(self.base_edge_attrs(key).cloned().unwrap_or_default()),
                },
                None => EdgeState {
                    weight,
                    attrs: Arc::default(),
                },
            };
            let records = Arc::make_mut(&mut pair.attrs);
            let k = fresh_key(records);
            records.insert(k.clone(), record(weight, attrs.clone()));
            pair.weight = pair.weight.min(weight);
            self.parallel.push(ParallelEdge {
                pair: key,
                key: k,
                weight,
                attrs,
            });
            pair
        } else {
            if alive {
                return Err(Error::EdgeExists(
                    self.id(tail).to_string(),
                    self.id(head).to_string(),
                ));
            }
            self.reindex_edge(key, Some(&attrs));
            EdgeState { weight, attrs }
        };
        if !alive {
            if self.in_base(key) {
                self.miss(key, false);
            } else {
                self.link_extra(key);
            }
            self.edge_count += 1;
        }
        self.edges.insert(key, Some(state));
        self.counters.edges_created += 1;
        Ok(key)
    }

    /// Replaces the attributes of a live node.
    pub(crate) fn set_node_attrs(&mut self, v: u32, attrs: Attrs) {
        debug_assert!(self.node_alive(v), "a deleted node would come back");
        self.reindex(v, Some(&attrs));
        self.nodes.insert(v, Some(Arc::new(attrs)));
    }

    /// Replaces the weight and attributes of a live edge of a simple graph.
    pub(crate) fn set_edge(&mut self, key: (u32, u32), state: EdgeState) {
        debug_assert!(self.edge_alive(key), "a deleted edge would come back");
        self.reindex_edge(key, Some(&state.attrs));
        self.edges.insert(key, Some(state));
    }

    /// The live edges at `v` (keys), each once.
    pub(crate) fn incident(&self, v: u32) -> Vec<(u32, u32)> {
        let mut out: Vec<(u32, u32)> = self
            .neighbors(v, Dir::Both)
            .into_iter()
            .map(|(_, e)| e)
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Deletes a live edge (in a multigraph, every parallel edge of the pair).
    pub(crate) fn delete_edge(&mut self, key: (u32, u32)) {
        let parallel = if self.multigraph() {
            self.edge_attrs(key.0, key.1).map_or(0, Attrs::len) as u64
        } else {
            self.reindex_edge(key, None);
            1
        };
        if self.in_base(key) {
            self.edges.insert(key, None);
            self.miss(key, true);
            if self.multigraph() {
                self.cleared.insert(key);
            }
        } else {
            self.edges.remove(&key);
            self.unlink_extra(key);
        }
        poll_by(self.parallel.len() / 16);
        self.parallel.retain(|p| p.pair != key);
        self.edge_count -= 1;
        self.counters.edges_deleted += parallel;
        self.deletions += 1;
        self.deleted_edges.insert(key, self.deletions);
    }

    /// Deletes a live node without edges.
    pub(crate) fn delete_node(&mut self, v: u32) {
        self.reindex(v, None);
        self.nodes.insert(v, None);
        self.counters.nodes_deleted += 1;
        self.deletions += 1;
    }

    pub(crate) fn has_changes(&self) -> bool {
        !(self.nodes.is_empty() && self.edges.is_empty())
    }

    /// Applies the statement's changes to `graph` (whose working state is still the one the
    /// store started from) in one all-or-nothing transaction.
    pub(crate) fn apply(&self, graph: &mut Graph) -> Result<()> {
        let ticker = Ticker::new();
        if !self.has_changes() {
            return Ok(());
        }
        let multi = self.multigraph();
        let id = |v: u32| self.id(v).clone();
        let attrs_of = |v: u32| -> Option<&Attrs> {
            (v < self.base_n).then(|| self.base.node_attrs(v)).flatten()
        };
        // Deleted and changed edges of the workspace, in key order.
        let mut removed: Vec<(Arc<str>, Arc<str>)> = Vec::new();
        let mut reweighted: Vec<(Arc<str>, Arc<str>, u64)> = Vec::new();
        let mut edge_sets: Vec<EdgeAttrWrite> = Vec::new();
        let mut edge_unsets: Vec<(Arc<str>, Arc<str>, Arc<str>)> = Vec::new();
        let mut added: Vec<(Arc<str>, Arc<str>, u64)> = Vec::new();
        let mut keys: Vec<&(u32, u32)> = self.edges.keys().collect();
        cancel::sort_by(&mut keys, |a, b| {
            self.node_order(a.0, b.0)
                .then_with(|| self.node_order(a.1, b.1))
        });
        for &key in keys {
            ticker.tick();
            let state = &self.edges[&key];
            let (u, v) = (id(key.0), id(key.1));
            if multi {
                // Parallel edges are added below; projected edges of the view that lost every
                // parallel edge are removed first.
                if self.cleared.contains(&key) {
                    removed.push((u, v));
                }
                continue;
            }
            match (self.in_base(key), state) {
                (true, None) => removed.push((u, v)),
                (false, None) => {}
                (false, Some(s)) => {
                    added.push((u.clone(), v.clone(), s.weight));
                    for (k, x) in s.attrs.iter() {
                        edge_sets.push((u.clone(), v.clone(), k.clone(), x.clone()));
                    }
                }
                (true, Some(s)) => {
                    let before = self.base.edge_weight(key.0, key.1);
                    if before != Some(s.weight) {
                        reweighted.push((u.clone(), v.clone(), s.weight));
                    }
                    let old = self.base_edge_attrs(key);
                    diff_attrs(old, &s.attrs, |k, x| match x {
                        Some(x) => edge_sets.push((u.clone(), v.clone(), k.clone(), x.clone())),
                        None => edge_unsets.push((u.clone(), v.clone(), k.clone())),
                    });
                }
            }
        }
        let mut deleted: Vec<Arc<str>> = Vec::new();
        let mut created: Vec<Arc<str>> = Vec::new();
        let mut node_sets: Vec<(Arc<str>, Arc<str>, Value)> = Vec::new();
        let mut node_unsets: Vec<(Arc<str>, Arc<str>)> = Vec::new();
        let mut touched: Vec<&u32> = self.nodes.keys().collect();
        cancel::sort_by(&mut touched, |a, b| self.node_order(**a, **b));
        for &v in touched {
            ticker.tick();
            let name = id(v);
            match (&self.nodes[&v], v < self.base_n) {
                (None, true) => deleted.push(name),
                (None, false) => {}
                (Some(attrs), base) => {
                    if !base {
                        created.push(name.clone());
                    }
                    diff_attrs(attrs_of(v), attrs, |k, x| match x {
                        Some(x) => node_sets.push((name.clone(), k.clone(), x.clone())),
                        None => node_unsets.push((name.clone(), k.clone())),
                    });
                }
            }
        }
        graph.transaction(|g| {
            if multi {
                g.unlocked(|g| g.remove_edges(removed))?;
            } else {
                g.remove_edges(removed)?;
            }
            g.remove_nodes(&deleted)?;
            g.add_nodes(&created)?;
            g.set_node_attrs(node_sets)?;
            g.remove_node_attrs(node_unsets)?;
            if multi {
                g.add_parallel_edges(self.parallel.iter().map(|p| {
                    let (u, v) = (self.id(p.pair.0), self.id(p.pair.1));
                    let attrs = p.attrs.iter().map(|(k, x)| (k.clone(), x.clone()));
                    (u, v, Some(&p.key), p.weight, attrs)
                }))?;
            } else {
                g.add_edges(added)?;
                g.set_weights(reweighted)?;
                g.set_edge_attrs(edge_sets)?;
                g.remove_edge_attrs(edge_unsets)?;
            }
            Ok(())
        })
    }

    fn base_edge_attrs(&self, (tail, head): (u32, u32)) -> Option<&Attrs> {
        self.base.edge_attrs(tail, head)
    }
}

/// Calls `f(key, new value)` for every attribute that differs between `old` and `new` (`None`
/// for a removed one), in key order.
fn diff_attrs(old: Option<&Attrs>, new: &Attrs, mut f: impl FnMut(&Arc<str>, Option<&Value>)) {
    let empty = Attrs::new();
    let old = old.unwrap_or(&empty);
    for (k, x) in new {
        if old.get(k) != Some(x) {
            f(k, Some(x));
        }
    }
    for k in old.keys() {
        if !new.contains_key(k) {
            f(k, None);
        }
    }
}

impl GraphView for Store {
    type Nodes<'a> = Box<dyn Iterator<Item = u32> + 'a>;

    fn nodes(&self) -> Self::Nodes<'_> {
        // (The base has no other nodes than those that were alive when the statement started.)
        let deleted = |v: u32| matches!(self.nodes.get(&v), Some(None));
        let mut base = self.base.nodes().filter(move |&v| !deleted(v)).peekable();
        let created = self.new_order.values().copied();
        let mut created = created.filter(|&v| self.node_alive(v)).peekable();
        Box::new(std::iter::from_fn(move || {
            match (created.peek(), base.peek()) {
                (Some(&c), Some(&v)) if self.node_order(c, v) == Ordering::Less => created.next(),
                (_, Some(_)) => base.next(),
                _ => created.next(),
            }
        }))
    }

    fn node_count(&self) -> usize {
        let deleted = self.counters.nodes_deleted as usize;
        self.base.node_count() + self.new_ids.len() - deleted
    }

    fn find(&self, id: &str) -> Option<u32> {
        let v = self
            .new_order
            .get(id)
            .copied()
            .or_else(|| self.base.find(id));
        v.filter(|&v| self.node_alive(v))
    }

    fn index(&self, kind: &Kind) -> Option<&Values> {
        self.lookups.values(kind)
    }

    fn types(&self) -> Option<&Types> {
        self.lookups.types()
    }

    fn note_untyped(&self, tried: usize) {
        self.base.note_untyped(tried);
    }

    fn indexed(&self, entry: u32) -> u32 {
        match (entry as usize).checked_sub(self.base.state.bound) {
            None => self.base.indexed(entry),
            Some(i) => self.base_n + i as u32,
        }
    }

    fn entry(&self, v: u32) -> u32 {
        if v < self.base_n {
            self.base.entry(v)
        } else {
            v - self.base_n + self.base.state.bound as u32
        }
    }

    fn exhausted(&self) -> Option<Lack> {
        self.base.exhausted()
    }

    fn give_up(&self) {
        self.base.give_up();
    }

    fn is_directed(&self) -> bool {
        self.base.directed()
    }

    fn edge_count(&self) -> usize {
        self.edge_count
    }

    fn walk(&self, v: u32, dir: Dir) -> Walk<'_> {
        if self.edges.is_empty() && v < self.base_n {
            return self.base.walk(v, dir);
        }
        let list = |incoming| self.adjacency(v, incoming).into_iter();
        match dir {
            _ if !self.base.directed() => Box::new(list(false).map(move |n| (n, self.key(v, n)))),
            Dir::Out => Box::new(list(false).map(move |n| (n, (v, n)))),
            Dir::In => Box::new(list(true).map(move |n| (n, (n, v)))),
            Dir::Both => Box::new(merged(v, list(false), list(true), |a, b| {
                self.node_order(a, b)
            })),
        }
    }

    fn edge_between(&self, tail: u32, head: u32) -> Option<(u32, u32)> {
        Some(self.key(tail, head)).filter(|&key| self.edge_alive(key))
    }

    fn node_attrs(&self, v: u32) -> Option<&Attrs> {
        match self.nodes.get(&v) {
            Some(state) => state.as_deref(),
            None if v < self.base_n => self.base.node_attrs(v),
            None => None,
        }
    }

    fn edge_attrs(&self, tail: u32, head: u32) -> Option<&Attrs> {
        let key = (tail, head);
        match self.edges.get(&key) {
            Some(state) => state.as_ref().map(|s| &*s.attrs),
            None => self.base_edge_attrs(key),
        }
    }

    fn weight(&self, tail: u32, head: u32) -> u64 {
        match self.edges.get(&(tail, head)) {
            Some(Some(s)) => s.weight,
            _ => self.base.weight(tail, head),
        }
    }

    fn id(&self, v: u32) -> &Arc<str> {
        if v < self.base_n {
            self.base.id(v)
        } else {
            &self.new_ids[(v - self.base_n) as usize]
        }
    }

    fn out_degree(&self, v: u32) -> usize {
        self.length(v, false)
    }

    fn in_degree(&self, v: u32) -> usize {
        self.length(v, self.base.directed())
    }

    fn degree(&self, v: u32) -> usize {
        if self.base.directed() {
            self.out_degree(v) + self.in_degree(v)
        } else {
            self.out_degree(v)
        }
    }

    fn node_order(&self, a: u32, b: u32) -> Ordering {
        if a < self.base_n && b < self.base_n {
            self.base.node_order(a, b)
        } else {
            self.id(a).as_bytes().cmp(self.id(b).as_bytes())
        }
    }
}
