//! Mutable workspaces ([`Graph`]) and immutable versions ([`Snapshot`]).
//!
//! Storage layout: a persistent trie ([`crate::pvec`]) maps node handles to a node entry with
//! two independently shared adjacency buckets (`out` and `inc`; undirected graphs only use
//! `out`). Buckets are sorted by the neighbor's external ID in UTF-8 byte order, so every
//! traversal sees neighbors in that order without sorting. An edit copies the trie path to
//! the touched node entries and rebuilds only the touched buckets (`O(degree)`); every other
//! node entry and bucket stays shared with the parent version.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, OnceLock};

use crate::error::{Error, Result};
use crate::pvec::{CopyStats, PVec};
use crate::symbols::{Handle, MAX_HANDLES, NamesView};
use crate::version::{
    CommitDelta, EdgeChange, Lineage, NodeChange, VersionId, VersionMeta, descendant_path,
};

/// Adjacency entry: neighbor handle plus weight, packed into 12 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Adj {
    pub(crate) node: Handle,
    w: [u32; 2],
}

impl Adj {
    #[inline]
    pub(crate) fn new(node: Handle, weight: u64) -> Self {
        Adj {
            node,
            w: [weight as u32, (weight >> 32) as u32],
        }
    }

    #[inline]
    pub(crate) fn weight(&self) -> u64 {
        ((self.w[1] as u64) << 32) | self.w[0] as u64
    }
}

pub(crate) type Bucket = Arc<[Adj]>;

fn empty_bucket() -> Bucket {
    static EMPTY: OnceLock<Bucket> = OnceLock::new();
    EMPTY.get_or_init(|| Arc::from(Vec::new())).clone()
}

/// Per-node storage. `inc` is unused (always empty) for undirected graphs.
#[derive(Clone)]
pub(crate) struct NodeEntry {
    pub(crate) out: Bucket,
    pub(crate) inc: Bucket,
}

impl NodeEntry {
    fn empty() -> Self {
        NodeEntry {
            out: empty_bucket(),
            inc: empty_bucket(),
        }
    }
}

/// Binary search for `target` in a bucket sorted by external ID.
#[inline]
pub(crate) fn bucket_find(
    b: &[Adj],
    target: Handle,
    names: &NamesView,
) -> std::result::Result<usize, usize> {
    let key = names.get(target);
    b.binary_search_by(|a| {
        if a.node == target {
            Ordering::Equal
        } else {
            names.get(a.node).cmp(key)
        }
    })
}

/// Logical graph content of one version.
#[derive(Clone, Default)]
pub(crate) struct GraphState {
    pub(crate) nodes: PVec<Option<NodeEntry>>,
    pub(crate) edge_count: usize,
    /// One past the largest handle ever stored (dense algorithm arrays use this length).
    pub(crate) bound: usize,
    /// Upper bound on every edge weight stored in this version: the largest weight ever written
    /// on its history. Like `bound`, it never decreases from an ancestor to a descendant.
    pub(crate) weight_bound: u64,
}

impl GraphState {
    /// Whether every distance a shortest-path computation on this version can produce fits in
    /// `u64`: a tentative distance has at most `bound - 1` settled edges plus one more, each of
    /// weight at most `weight_bound`. Because both bounds only grow along history, distances
    /// of every ancestor version fit as well.
    #[inline]
    pub(crate) fn distances_fit_u64(&self) -> bool {
        (self.bound as u128) * (self.weight_bound as u128) <= u64::MAX as u128
    }
    #[inline]
    pub(crate) fn entry(&self, h: Handle) -> Option<&NodeEntry> {
        self.nodes.get(h as usize).and_then(Option::as_ref)
    }

    #[inline]
    pub(crate) fn contains(&self, h: Handle) -> bool {
        self.entry(h).is_some()
    }

    /// Outgoing arcs (directed) or incident edges (undirected), sorted by neighbor ID.
    #[inline]
    pub(crate) fn out(&self, h: Handle) -> &[Adj] {
        self.entry(h).map_or(&[], |e| &e.out)
    }

    #[inline]
    pub(crate) fn inc(&self, h: Handle) -> &[Adj] {
        self.entry(h).map_or(&[], |e| &e.inc)
    }

    pub(crate) fn edge_weight(&self, u: Handle, v: Handle, names: &NamesView) -> Option<u64> {
        let b = &self.entry(u)?.out;
        bucket_find(b, v, names).ok().map(|i| b[i].weight())
    }

    pub(crate) fn node_count(&self) -> usize {
        self.nodes.len()
    }
}

/// Copy-on-write counters for graph storage edits in one workspace (diagnostics).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorageStats {
    /// Shared trie nodes copied by path copying.
    pub trie_nodes_copied: u64,
    /// Trie nodes allocated for previously empty regions.
    pub trie_nodes_created: u64,
    /// Adjacency buckets rebuilt (each rebuild allocates one bucket of the node's degree).
    pub buckets_rebuilt: u64,
    /// Adjacency entries written into rebuilt buckets.
    pub bucket_entries_written: u64,
}

/// Normalized pending changes: first `before`, last `after` per key.
#[derive(Default, Clone)]
struct Pending {
    nodes: HashMap<Handle, (bool, bool)>,
    edges: HashMap<(Handle, Handle), (Option<u64>, Option<u64>)>,
}

impl Pending {
    fn node(&mut self, h: Handle, before: bool, after: bool) {
        self.nodes
            .entry(h)
            .and_modify(|e| e.1 = after)
            .or_insert((before, after));
    }

    fn edge(&mut self, key: (Handle, Handle), before: Option<u64>, after: Option<u64>) {
        self.edges
            .entry(key)
            .and_modify(|e| e.1 = after)
            .or_insert((before, after));
    }

    fn into_delta(self) -> CommitDelta {
        let mut nodes: Vec<NodeChange> = self
            .nodes
            .into_iter()
            .filter(|(_, (b, a))| b != a)
            .map(|(node, (before, after))| NodeChange {
                node,
                before,
                after,
            })
            .collect();
        nodes.sort_unstable_by_key(|c| c.node);
        let mut edges: Vec<EdgeChange> = self
            .edges
            .into_iter()
            .filter(|(_, (b, a))| b != a)
            .map(|((u, v), (before, after))| EdgeChange {
                u,
                v,
                before,
                after,
            })
            .collect();
        edges.sort_unstable_by_key(|c| (c.u, c.v));
        CommitDelta {
            nodes: nodes.into(),
            edges: edges.into(),
        }
    }
}

/// A mutable working branch.
///
/// Edits are staged in the workspace until [`Graph::commit`] freezes them into an immutable
/// [`Snapshot`]. Every failed edit leaves the workspace state and its pending change set
/// untouched. Node IDs are nonempty UTF-8 strings compared byte-wise; nodes are never created
/// implicitly.
///
/// ```
/// use chronograph_core::{Error, Graph};
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["x", "y"])?;
/// g.add_edge("x", "y", 7)?;
/// assert_eq!(g.add_edge("y", "x", 1), Err(Error::EdgeExists("y".into(), "x".into())));
/// assert_eq!(g.add_edge("x", "z", 1), Err(Error::NodeNotFound("z".into())));
/// let v1 = g.commit("first");
/// let mut branch = v1.branch(); // O(1): shares all storage with v1
/// branch.remove_node("y")?;
/// let v2 = branch.commit("without y");
/// assert_eq!((v1.edge_count(), v2.edge_count()), (1, 0));
/// assert_eq!(v2.parent_id(), Some(v1.version_id()));
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub struct Graph {
    lineage: Arc<Lineage>,
    parent: Option<Arc<VersionMeta>>,
    pub(crate) state: GraphState,
    /// `None` for a workspace without parent (nothing to diff against).
    pending: Option<Pending>,
    dirty: bool,
    storage: StorageStats,
}

impl fmt::Debug for Graph {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Graph")
            .field("directed", &self.lineage.directed)
            .field("nodes", &self.state.node_count())
            .field("edges", &self.state.edge_count)
            .field("parent", &self.parent.as_ref().map(|p| p.id()))
            .field("dirty", &self.dirty)
            .finish()
    }
}

impl Graph {
    /// Creates an empty workspace that starts a new lineage.
    pub fn new(directed: bool) -> Self {
        Graph {
            lineage: Lineage::new(directed),
            parent: None,
            state: GraphState::default(),
            pending: None,
            dirty: false,
            storage: StorageStats::default(),
        }
    }

    /// Shorthand for `Graph::new(true)`.
    pub fn directed() -> Self {
        Self::new(true)
    }

    /// Shorthand for `Graph::new(false)`.
    pub fn undirected() -> Self {
        Self::new(false)
    }

    /// Whether edge orientation matters.
    pub fn is_directed(&self) -> bool {
        self.lineage.directed
    }

    /// Number of nodes in the working state.
    pub fn node_count(&self) -> usize {
        self.state.node_count()
    }

    /// Number of logical edges in the working state (a self-loop counts once).
    pub fn edge_count(&self) -> usize {
        self.state.edge_count
    }

    /// Version this workspace was branched from or last committed, if any.
    pub fn parent_id(&self) -> Option<VersionId> {
        self.parent.as_ref().map(|p| p.id())
    }

    /// Whether any edit succeeded since the last commit (net-zero edits included).
    pub fn has_uncommitted_edits(&self) -> bool {
        self.dirty
    }

    /// Copy-on-write counters accumulated by edits in this workspace.
    pub fn storage_stats(&self) -> StorageStats {
        self.storage
    }

    /// Whether `id` is a node of the working state.
    pub fn has_node(&self, id: &str) -> bool {
        self.lineage
            .symbols
            .lookup(id)
            .is_some_and(|h| self.state.contains(h))
    }

    /// Whether the edge exists (either orientation for undirected graphs).
    pub fn has_edge(&self, u: &str, v: &str) -> bool {
        match (self.find(u), self.find(v)) {
            (Some(hu), Some(hv)) => self
                .state
                .edge_weight(hu, hv, &self.lineage.symbols.view())
                .is_some(),
            _ => false,
        }
    }

    /// Weight of an existing edge.
    pub fn weight(&self, u: &str, v: &str) -> Result<u64> {
        let (hu, hv) = (self.resolve(u)?, self.resolve(v)?);
        self.state
            .edge_weight(hu, hv, &self.lineage.symbols.view())
            .ok_or_else(|| Error::EdgeNotFound(u.into(), v.into()))
    }

    fn find(&self, id: &str) -> Option<Handle> {
        self.lineage
            .symbols
            .lookup(id)
            .filter(|&h| self.state.contains(h))
    }

    fn resolve(&self, id: &str) -> Result<Handle> {
        self.find(id).ok_or_else(|| Error::NodeNotFound(id.into()))
    }

    #[inline]
    fn key(&self, u: Handle, v: Handle) -> (Handle, Handle) {
        if self.lineage.directed || u <= v {
            (u, v)
        } else {
            (v, u)
        }
    }

    fn note_node(&mut self, h: Handle, before: bool, after: bool) {
        self.dirty = true;
        if let Some(p) = &mut self.pending {
            p.node(h, before, after);
        }
    }

    fn note_edge(&mut self, key: (Handle, Handle), before: Option<u64>, after: Option<u64>) {
        self.dirty = true;
        if let Some(p) = &mut self.pending {
            p.edge(key, before, after);
        }
    }

    fn update_entry(&mut self, h: Handle, f: impl FnOnce(&mut NodeEntry, &mut StorageStats)) {
        let mut copies = CopyStats::default();
        let storage = &mut self.storage;
        self.state
            .nodes
            .update(h as usize, &mut copies, |slot| match slot {
                Some(entry) => f(entry, storage),
                None => unreachable!("validated node {h} missing"),
            });
        self.storage.trie_nodes_copied += copies.copied;
        self.storage.trie_nodes_created += copies.created;
    }

    fn put_node(&mut self, h: Handle) {
        let mut copies = CopyStats::default();
        self.state
            .nodes
            .set(h as usize, Some(NodeEntry::empty()), &mut copies);
        self.state.bound = self.state.bound.max(h as usize + 1);
        self.storage.trie_nodes_copied += copies.copied;
        self.storage.trie_nodes_created += copies.created;
    }

    /// Inserts `adj` into the `out` (or `inc`) bucket of `h`.
    fn bucket_insert(&mut self, h: Handle, adj: Adj, incoming: bool, names: &NamesView) {
        self.update_entry(h, |e, st| {
            let b = if incoming { &mut e.inc } else { &mut e.out };
            let pos = match bucket_find(b, adj.node, names) {
                Ok(_) => unreachable!("validated edge already present"),
                Err(p) => p,
            };
            let rebuilt: Bucket = b[..pos]
                .iter()
                .copied()
                .chain(std::iter::once(adj))
                .chain(b[pos..].iter().copied())
                .collect();
            st.buckets_rebuilt += 1;
            st.bucket_entries_written += rebuilt.len() as u64;
            *b = rebuilt;
        });
    }

    fn bucket_remove(&mut self, h: Handle, target: Handle, incoming: bool, names: &NamesView) {
        self.update_entry(h, |e, st| {
            let b = if incoming { &mut e.inc } else { &mut e.out };
            let pos = match bucket_find(b, target, names) {
                Ok(p) => p,
                Err(_) => unreachable!("validated edge missing"),
            };
            let rebuilt: Bucket = b[..pos].iter().chain(&b[pos + 1..]).copied().collect();
            st.buckets_rebuilt += 1;
            st.bucket_entries_written += rebuilt.len() as u64;
            *b = rebuilt;
        });
    }

    fn bucket_reweigh(
        &mut self,
        h: Handle,
        target: Handle,
        weight: u64,
        incoming: bool,
        names: &NamesView,
    ) {
        self.update_entry(h, |e, st| {
            let b = if incoming { &mut e.inc } else { &mut e.out };
            let pos = match bucket_find(b, target, names) {
                Ok(p) => p,
                Err(_) => unreachable!("validated edge missing"),
            };
            if let Some(slice) = Arc::get_mut(b) {
                slice[pos] = Adj::new(target, weight);
            } else {
                let rebuilt: Bucket = b
                    .iter()
                    .enumerate()
                    .map(|(i, a)| {
                        if i == pos {
                            Adj::new(target, weight)
                        } else {
                            *a
                        }
                    })
                    .collect();
                st.buckets_rebuilt += 1;
                st.bucket_entries_written += rebuilt.len() as u64;
                *b = rebuilt;
            }
        });
    }

    fn link(&mut self, u: Handle, v: Handle, w: u64, names: &NamesView) {
        self.bucket_insert(u, Adj::new(v, w), false, names);
        if self.lineage.directed {
            self.bucket_insert(v, Adj::new(u, w), true, names);
        } else if u != v {
            self.bucket_insert(v, Adj::new(u, w), false, names);
        }
    }

    fn unlink(&mut self, u: Handle, v: Handle, names: &NamesView) {
        self.bucket_remove(u, v, false, names);
        if self.lineage.directed {
            self.bucket_remove(v, u, true, names);
        } else if u != v {
            self.bucket_remove(v, u, false, names);
        }
    }

    /// Adds an isolated node. Errors: empty ID, node already present.
    pub fn add_node(&mut self, id: &str) -> Result<()> {
        self.add_nodes([id])
    }

    /// Adds nodes atomically: either every node is added or none is (duplicates within the
    /// batch, empty IDs and existing nodes are rejected before any change).
    pub fn add_nodes<I, S>(&mut self, ids: I) -> Result<()>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let ids: Vec<S> = ids.into_iter().collect();
        let mut seen: HashSet<&str> = HashSet::with_capacity(ids.len());
        let mut fresh = 0usize;
        for id in &ids {
            let id = id.as_ref();
            if id.is_empty() {
                return Err(Error::EmptyNodeId);
            }
            if !seen.insert(id) {
                return Err(Error::DuplicateNode(id.into()));
            }
            match self.lineage.symbols.lookup(id) {
                Some(h) if self.state.contains(h) => return Err(Error::NodeExists(id.into())),
                Some(_) => {}
                None => fresh += 1,
            }
        }
        if self.lineage.symbols.len().saturating_add(fresh) > MAX_HANDLES {
            return Err(Error::CapacityExceeded);
        }
        let handles = self
            .lineage
            .symbols
            .intern_many(ids.iter().map(AsRef::as_ref))?;
        for h in handles {
            self.put_node(h);
            self.note_node(h, false, true);
        }
        Ok(())
    }

    /// Removes a node and all incident edges. Re-adding the same ID later yields an isolated
    /// node; removed edges are never resurrected.
    pub fn remove_node(&mut self, id: &str) -> Result<()> {
        let h = self.resolve(id)?;
        let names = self.lineage.symbols.view();
        let entry = self.state.entry(h).cloned().expect("resolved node present");
        let mut removed = 0usize;
        for a in entry.out.iter() {
            if a.node != h {
                let incoming = self.lineage.directed;
                self.bucket_remove(a.node, h, incoming, &names);
            }
            let key = self.key(h, a.node);
            self.note_edge(key, Some(a.weight()), None);
            removed += 1;
        }
        if self.lineage.directed {
            for a in entry.inc.iter() {
                if a.node != h {
                    self.bucket_remove(a.node, h, false, &names);
                    self.note_edge((a.node, h), Some(a.weight()), None);
                    removed += 1;
                }
            }
        }
        let mut copies = CopyStats::default();
        self.state.nodes.set(h as usize, None, &mut copies);
        self.storage.trie_nodes_copied += copies.copied;
        self.state.edge_count -= removed;
        self.note_node(h, true, false);
        Ok(())
    }

    /// Adds an edge. Errors: missing endpoint (`NodeNotFound`), existing edge (`EdgeExists`).
    pub fn add_edge(&mut self, u: &str, v: &str, weight: u64) -> Result<()> {
        let (hu, hv) = (self.resolve(u)?, self.resolve(v)?);
        let names = self.lineage.symbols.view();
        if self.state.edge_weight(hu, hv, &names).is_some() {
            return Err(Error::EdgeExists(u.into(), v.into()));
        }
        self.link(hu, hv, weight, &names);
        self.state.edge_count += 1;
        self.state.weight_bound = self.state.weight_bound.max(weight);
        let key = self.key(hu, hv);
        self.note_edge(key, None, Some(weight));
        Ok(())
    }

    /// Adds edges atomically. Endpoints must exist; existing edges and duplicates within the
    /// batch (either orientation for undirected graphs) are rejected before any change.
    /// Buckets touched by the batch are rebuilt once per node.
    pub fn add_edges<I, S>(&mut self, edges: I) -> Result<()>
    where
        I: IntoIterator<Item = (S, S, u64)>,
        S: AsRef<str>,
    {
        let edges: Vec<(S, S, u64)> = edges.into_iter().collect();
        let names = self.lineage.symbols.view();
        let mut keys: HashSet<(Handle, Handle)> = HashSet::with_capacity(edges.len());
        let mut resolved: Vec<(Handle, Handle, u64)> = Vec::with_capacity(edges.len());
        for (u, v, w) in &edges {
            let (u, v) = (u.as_ref(), v.as_ref());
            let (hu, hv) = (self.resolve(u)?, self.resolve(v)?);
            if self.state.edge_weight(hu, hv, &names).is_some() {
                return Err(Error::EdgeExists(u.into(), v.into()));
            }
            if !keys.insert(self.key(hu, hv)) {
                return Err(Error::DuplicateEdge(u.into(), v.into()));
            }
            resolved.push((hu, hv, *w));
        }
        drop(keys);
        self.bulk_link(&resolved, &names);
        self.state.edge_count += resolved.len();
        for &(hu, hv, w) in &resolved {
            self.state.weight_bound = self.state.weight_bound.max(w);
            let key = self.key(hu, hv);
            self.note_edge(key, None, Some(w));
        }
        Ok(())
    }

    fn bulk_link(&mut self, edges: &[(Handle, Handle, u64)], names: &NamesView) {
        if edges.is_empty() {
            return;
        }
        // (owner, incoming bucket?, entry)
        let mut adds: Vec<(Handle, bool, Adj)> = Vec::with_capacity(edges.len() * 2);
        for &(u, v, w) in edges {
            adds.push((u, false, Adj::new(v, w)));
            if self.lineage.directed {
                adds.push((v, true, Adj::new(u, w)));
            } else if u != v {
                adds.push((v, false, Adj::new(u, w)));
            }
        }
        // Rank neighbors by external ID once, then sort entries by integer keys.
        let mut uniq: Vec<Handle> = adds.iter().map(|a| a.2.node).collect();
        uniq.sort_unstable();
        uniq.dedup();
        uniq.sort_unstable_by(|&a, &b| names.get(a).cmp(names.get(b)));
        let max = uniq.iter().copied().max().unwrap_or(0) as usize;
        let mut rank = vec![0u32; max + 1];
        for (r, &h) in uniq.iter().enumerate() {
            rank[h as usize] = r as u32;
        }
        adds.sort_unstable_by_key(|&(owner, incoming, a)| (owner, incoming, rank[a.node as usize]));
        let mut i = 0;
        while i < adds.len() {
            let (owner, incoming) = (adds[i].0, adds[i].1);
            let mut j = i;
            while j < adds.len() && adds[j].0 == owner && adds[j].1 == incoming {
                j += 1;
            }
            let fresh: Vec<Adj> = adds[i..j].iter().map(|a| a.2).collect();
            self.update_entry(owner, |e, st| {
                let b = if incoming { &mut e.inc } else { &mut e.out };
                let merged: Bucket = if b.is_empty() {
                    Arc::from(fresh)
                } else {
                    let mut out = Vec::with_capacity(b.len() + fresh.len());
                    let (mut x, mut y) = (0, 0);
                    while x < b.len() && y < fresh.len() {
                        if names.get(b[x].node) < names.get(fresh[y].node) {
                            out.push(b[x]);
                            x += 1;
                        } else {
                            out.push(fresh[y]);
                            y += 1;
                        }
                    }
                    out.extend_from_slice(&b[x..]);
                    out.extend_from_slice(&fresh[y..]);
                    Arc::from(out)
                };
                st.buckets_rebuilt += 1;
                st.bucket_entries_written += merged.len() as u64;
                *b = merged;
            });
            i = j;
        }
    }

    /// Removes an existing edge.
    pub fn remove_edge(&mut self, u: &str, v: &str) -> Result<()> {
        let (hu, hv) = (self.resolve(u)?, self.resolve(v)?);
        let names = self.lineage.symbols.view();
        let w = self
            .state
            .edge_weight(hu, hv, &names)
            .ok_or_else(|| Error::EdgeNotFound(u.into(), v.into()))?;
        self.unlink(hu, hv, &names);
        self.state.edge_count -= 1;
        let key = self.key(hu, hv);
        self.note_edge(key, Some(w), None);
        Ok(())
    }

    /// Changes the weight of an existing edge (one logical change, even if repeated).
    pub fn set_weight(&mut self, u: &str, v: &str, weight: u64) -> Result<()> {
        let (hu, hv) = (self.resolve(u)?, self.resolve(v)?);
        let names = self.lineage.symbols.view();
        let old = self
            .state
            .edge_weight(hu, hv, &names)
            .ok_or_else(|| Error::EdgeNotFound(u.into(), v.into()))?;
        self.bucket_reweigh(hu, hv, weight, false, &names);
        if self.lineage.directed {
            self.bucket_reweigh(hv, hu, weight, true, &names);
        } else if hu != hv {
            self.bucket_reweigh(hv, hu, weight, false, &names);
        }
        self.state.weight_bound = self.state.weight_bound.max(weight);
        let key = self.key(hu, hv);
        self.note_edge(key, Some(old), Some(weight));
        Ok(())
    }

    /// Freezes the working state into a new immutable version and makes it this workspace's
    /// parent. Every commit, including an empty one, receives a new version ID.
    pub fn commit(&mut self, message: &str) -> Snapshot {
        let delta = self
            .pending
            .take()
            .map(Pending::into_delta)
            .unwrap_or_default();
        let parent = self.parent.take();
        let depth = parent.as_ref().map_or(0, |p| p.depth + 1);
        let meta = Arc::new(VersionMeta {
            lineage_id: self.lineage.id,
            seq: self.lineage.next_seq(),
            depth,
            parent,
            message: message.into(),
            delta,
        });
        self.parent = Some(meta.clone());
        self.pending = Some(Pending::default());
        self.dirty = false;
        Snapshot {
            inner: Arc::new(SnapshotInner {
                lineage: self.lineage.clone(),
                meta,
                state: self.state.clone(),
            }),
        }
    }
}

pub(crate) struct SnapshotInner {
    pub(crate) lineage: Arc<Lineage>,
    pub(crate) meta: Arc<VersionMeta>,
    pub(crate) state: GraphState,
}

/// An immutable, committed version of a graph.
///
/// Cloning is `O(1)`. A snapshot stays readable after the workspace that produced it and
/// every other handle are dropped. Snapshots are `Send + Sync`.
#[derive(Clone)]
pub struct Snapshot {
    pub(crate) inner: Arc<SnapshotInner>,
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("version_id", &self.version_id())
            .field("directed", &self.is_directed())
            .field("nodes", &self.node_count())
            .field("edges", &self.edge_count())
            .field("message", &self.message())
            .finish()
    }
}

impl Snapshot {
    pub(crate) fn state(&self) -> &GraphState {
        &self.inner.state
    }

    pub(crate) fn meta(&self) -> &VersionMeta {
        &self.inner.meta
    }

    pub(crate) fn names(&self) -> NamesView {
        self.inner.lineage.symbols.view()
    }

    /// The lineage's ID-order rank table if it covers this version; computed (and cached)
    /// on request. See `SymbolTable::ranks`.
    pub(crate) fn tie_ranks(&self, compute: bool) -> Option<Arc<[u32]>> {
        self.inner
            .lineage
            .symbols
            .ranks(self.inner.state.bound, compute)
    }

    pub(crate) fn find(&self, id: &str) -> Option<Handle> {
        self.inner
            .lineage
            .symbols
            .lookup(id)
            .filter(|&h| self.inner.state.contains(h))
    }

    pub(crate) fn resolve(&self, id: &str) -> Result<Handle> {
        self.find(id).ok_or_else(|| Error::NodeNotFound(id.into()))
    }

    /// Whether both snapshots belong to the same lineage (share a root).
    pub fn same_lineage(&self, other: &Snapshot) -> bool {
        Arc::ptr_eq(&self.inner.lineage, &other.inner.lineage)
    }

    /// Whether both handles refer to the same version.
    pub fn same_version(&self, other: &Snapshot) -> bool {
        Arc::ptr_eq(&self.inner.meta, &other.inner.meta)
    }

    /// Opaque version identifier.
    pub fn version_id(&self) -> VersionId {
        self.inner.meta.id()
    }

    /// Parent version, `None` for the root.
    pub fn parent_id(&self) -> Option<VersionId> {
        self.inner.meta.parent.as_ref().map(|p| p.id())
    }

    /// Number of commits between the root and this version.
    pub fn depth(&self) -> u64 {
        self.inner.meta.depth
    }

    /// The versions from the root to this one as `(version_id, message)`, oldest first.
    /// Metadata only: ancestor graph states are not retained, so this lists commits rather than
    /// snapshots. `O(depth)`.
    pub fn history(&self) -> Vec<(VersionId, &str)> {
        let mut out = Vec::with_capacity(self.inner.meta.depth as usize + 1);
        let mut cur = Some(&*self.inner.meta);
        while let Some(meta) = cur {
            out.push((meta.id(), &*meta.message));
            cur = meta.parent.as_deref();
        }
        out.reverse();
        out
    }

    /// Whether this version is `other` or one of its ancestors (always `false` across
    /// lineages). `O(depth difference)`.
    pub fn is_ancestor_of(&self, other: &Snapshot) -> bool {
        self.same_lineage(other) && descendant_path(self.meta(), other.meta()).is_some()
    }

    /// Commit message.
    pub fn message(&self) -> &str {
        &self.inner.meta.message
    }

    /// Whether edge orientation matters.
    pub fn is_directed(&self) -> bool {
        self.inner.lineage.directed
    }

    /// Number of nodes.
    pub fn node_count(&self) -> usize {
        self.inner.state.node_count()
    }

    /// Number of logical edges (a self-loop counts once).
    pub fn edge_count(&self) -> usize {
        self.inner.state.edge_count
    }

    /// Membership test; unknown IDs return `false`.
    pub fn has_node(&self, id: &str) -> bool {
        self.find(id).is_some()
    }

    /// Edge test; unknown endpoints return `false`.
    pub fn has_edge(&self, u: &str, v: &str) -> bool {
        match (self.find(u), self.find(v)) {
            (Some(hu), Some(hv)) => self
                .inner
                .state
                .edge_weight(hu, hv, &self.names())
                .is_some(),
            _ => false,
        }
    }

    /// Weight of an existing edge (`NodeNotFound` / `EdgeNotFound` otherwise).
    pub fn weight(&self, u: &str, v: &str) -> Result<u64> {
        let (hu, hv) = (self.resolve(u)?, self.resolve(v)?);
        self.inner
            .state
            .edge_weight(hu, hv, &self.names())
            .ok_or_else(|| Error::EdgeNotFound(u.into(), v.into()))
    }

    /// All node IDs sorted by UTF-8 byte order. `O(n log n)`.
    pub fn nodes(&self) -> Vec<Arc<str>> {
        let names = self.names();
        let mut out: Vec<Arc<str>> = self
            .inner
            .state
            .nodes
            .iter()
            .map(|(h, _)| names.arc(h as Handle))
            .collect();
        out.sort_unstable();
        out
    }

    pub(crate) fn sorted_handles(&self, names: &NamesView) -> Vec<Handle> {
        let mut hs: Vec<Handle> = self
            .inner
            .state
            .nodes
            .iter()
            .map(|(h, _)| h as Handle)
            .collect();
        hs.sort_unstable_by(|&a, &b| names.get(a).cmp(names.get(b)));
        hs
    }

    /// All edges as `(u, v, weight)` sorted by `(u, v)` in UTF-8 byte order. Undirected
    /// edges are reported once with `u <= v`. `O(n log n + m)`.
    pub fn edges(&self) -> Vec<(Arc<str>, Arc<str>, u64)> {
        let names = self.names();
        let mut out = Vec::with_capacity(self.edge_count());
        for h in self.sorted_handles(&names) {
            let hn = names.get(h);
            for a in self.inner.state.out(h) {
                if self.is_directed() || hn <= names.get(a.node) {
                    out.push((names.arc(h), names.arc(a.node), a.weight()));
                }
            }
        }
        out
    }

    /// Outgoing `(neighbor, weight)` pairs (incident edges if undirected), sorted by ID.
    pub fn neighbors(&self, u: &str) -> Result<Vec<(Arc<str>, u64)>> {
        let h = self.resolve(u)?;
        let names = self.names();
        Ok(self
            .inner
            .state
            .out(h)
            .iter()
            .map(|a| (names.arc(a.node), a.weight()))
            .collect())
    }

    /// Incoming `(neighbor, weight)` pairs for directed graphs (same as `neighbors` if
    /// undirected), sorted by ID.
    pub fn predecessors(&self, u: &str) -> Result<Vec<(Arc<str>, u64)>> {
        let h = self.resolve(u)?;
        let names = self.names();
        let b = if self.is_directed() {
            self.inner.state.inc(h)
        } else {
            self.inner.state.out(h)
        };
        Ok(b.iter().map(|a| (names.arc(a.node), a.weight())).collect())
    }

    /// Number of outgoing arcs (incident edges if undirected; a self-loop counts once).
    pub fn out_degree(&self, u: &str) -> Result<usize> {
        Ok(self.inner.state.out(self.resolve(u)?).len())
    }

    /// Visits every node once, in unspecified order, without allocating. `O(n)`.
    pub fn for_each_node(&self, mut f: impl FnMut(&str)) {
        let names = self.names();
        for (h, _) in self.inner.state.nodes.iter() {
            f(names.get(h as Handle));
        }
    }

    /// Visits every logical edge once as `(u, v, weight)`, in unspecified order, without
    /// allocating. Undirected edges are visited once. `O(n + m)`.
    pub fn for_each_edge(&self, mut f: impl FnMut(&str, &str, u64)) {
        let names = self.names();
        let directed = self.is_directed();
        for (h, entry) in self.inner.state.nodes.iter() {
            let h = h as Handle;
            if let Some(entry) = entry {
                for a in entry.out.iter() {
                    if directed || h <= a.node {
                        f(names.get(h), names.get(a.node), a.weight());
                    }
                }
            }
        }
    }

    /// Starts an independent workspace at exactly this version (`O(1)`, no copying).
    pub fn branch(&self) -> Graph {
        Graph {
            lineage: self.inner.lineage.clone(),
            parent: Some(self.inner.meta.clone()),
            state: self.inner.state.clone(),
            pending: Some(Pending::default()),
            dirty: false,
            storage: StorageStats::default(),
        }
    }

    /// Diagnostic: how much graph storage this snapshot shares with `other` by pointer.
    pub fn storage_sharing(&self, other: &Snapshot) -> SharingReport {
        let (leaves, shared_leaves) = self
            .inner
            .state
            .nodes
            .leaf_sharing(&other.inner.state.nodes);
        let mut buckets = 0u64;
        let mut shared_buckets = 0u64;
        for (h, entry) in self.inner.state.nodes.iter() {
            let Some(entry) = entry else { continue };
            let theirs = other.inner.state.entry(h as Handle);
            for (mine, other_b) in [
                (&entry.out, theirs.map(|e| &e.out)),
                (&entry.inc, theirs.map(|e| &e.inc)),
            ] {
                if mine.is_empty() {
                    continue;
                }
                buckets += 1;
                if other_b.is_some_and(|o| Arc::ptr_eq(mine, o)) {
                    shared_buckets += 1;
                }
            }
        }
        SharingReport {
            leaves,
            shared_leaves,
            buckets,
            shared_buckets,
            trie_nodes: self.inner.state.nodes.node_count(),
        }
    }
}

/// Pointer-level sharing between two persistent structures (diagnostic, `O(size)`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SharingReport {
    /// Trie leaves of the left-hand structure.
    pub leaves: u64,
    /// Leaves that are the same allocation as the right-hand leaf at the same position.
    pub shared_leaves: u64,
    /// Nonempty adjacency buckets of the left-hand snapshot (0 for indexes).
    pub buckets: u64,
    /// Buckets that are the same allocation in both snapshots.
    pub shared_buckets: u64,
    /// Total trie nodes (branches and leaves) of the left-hand structure.
    pub trie_nodes: u64,
}
