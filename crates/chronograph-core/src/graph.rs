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

use crate::algorithms::frozen::Frozen;
use crate::error::{Error, Result};
use crate::pvec::{CopyStats, PVec};
use crate::sha256::{Sha256, hex};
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

/// Neighbor order used while merging a batch of edges into buckets (UTF-8 order of IDs, either
/// through the lineage's rank table or by direct comparison).
enum NeighborOrder {
    Ranks(Arc<[u32]>),
    Names,
}

/// Position (in input order) of the first key equal to an earlier key, if any. Sorting instead
/// of hashing keeps this linear (radix sort) with no input-dependent hash collisions.
fn first_duplicate(keys: impl Iterator<Item = (Handle, Handle)>) -> Option<usize> {
    let mut tagged: Vec<(u64, u32)> = keys
        .enumerate()
        .map(|(i, (a, b))| ((u64::from(a) << 32) | u64::from(b), i as u32))
        .collect();
    radix_sort(&mut tagged);
    tagged
        .windows(2)
        .filter(|w| w[0].0 == w[1].0)
        .map(|w| w[1].1 as usize)
        .min()
}

/// Stable LSD radix sort by the `u64` key (16-bit digits; digits equal across all keys are
/// skipped). Small inputs use a comparison sort. Equal keys keep their input order.
fn radix_sort(items: &mut Vec<(u64, u32)>) {
    if items.len() < 4096 {
        items.sort_unstable();
        return;
    }
    let mut buffer = vec![(0u64, 0u32); items.len()];
    let (mut low, mut high) = (u64::MAX, 0u64);
    for &(k, _) in items.iter() {
        low &= k;
        high |= k;
    }
    for shift in (0..64).step_by(16) {
        if (low >> shift) & 0xFFFF == (high >> shift) & 0xFFFF {
            continue; // every key has the same digit here
        }
        let mut counts = vec![0usize; 1 << 16];
        for &(k, _) in items.iter() {
            counts[((k >> shift) & 0xFFFF) as usize] += 1;
        }
        let mut sum = 0;
        for c in counts.iter_mut() {
            let n = *c;
            *c = sum;
            sum += n;
        }
        for &item in items.iter() {
            let d = ((item.0 >> shift) & 0xFFFF) as usize;
            buffer[counts[d]] = item;
            counts[d] += 1;
        }
        std::mem::swap(items, &mut buffer);
    }
}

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

    pub(crate) fn find(&self, id: &str) -> Option<Handle> {
        self.lineage
            .symbols
            .lookup(id)
            .filter(|&h| self.state.contains(h))
    }

    pub(crate) fn names_view(&self) -> NamesView {
        self.lineage.symbols.view()
    }

    /// Runs `f`; if it fails, the working state, pending changes and counters are restored to
    /// what they were before (an all-or-nothing composite edit). Costs one clone of the pending
    /// change set; the persistent graph state itself is shared, not copied.
    pub(crate) fn transaction<T>(&mut self, f: impl FnOnce(&mut Graph) -> Result<T>) -> Result<T> {
        let saved = (
            self.state.clone(),
            self.pending.clone(),
            self.dirty,
            self.storage,
        );
        let out = f(self);
        if out.is_err() {
            (self.state, self.pending, self.dirty, self.storage) = saved;
        }
        out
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
        if ids.is_empty() {
            return Ok(());
        }
        let mut seen: HashSet<&str> = HashSet::with_capacity(ids.len());
        for id in &ids {
            let id = id.as_ref();
            if id.is_empty() {
                return Err(Error::EmptyNodeId);
            }
            if !seen.insert(id) {
                return Err(Error::DuplicateNode(id.into()));
            }
        }
        drop(seen);
        let known = self
            .lineage
            .symbols
            .lookup_many(ids.iter().map(AsRef::as_ref));
        let mut fresh = 0usize;
        for (id, h) in ids.iter().zip(&known) {
            match h {
                Some(h) if self.state.contains(*h) => {
                    return Err(Error::NodeExists(id.as_ref().into()));
                }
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
        if self.state.nodes.len() == 0 {
            // Bulk load into an empty version: build the trie bottom-up in one pass.
            let bound = self
                .state
                .bound
                .max(handles.iter().map(|&h| h as usize + 1).max().unwrap_or(0));
            let mut dense: Vec<Option<NodeEntry>> = vec![None; bound];
            for &h in &handles {
                dense[h as usize] = Some(NodeEntry::empty());
            }
            self.state.nodes = PVec::from_dense(&dense);
            self.state.bound = bound;
            self.storage.trie_nodes_created += self.state.nodes.node_count();
            for &h in &handles {
                self.note_node(h, false, true);
            }
        } else {
            for h in handles {
                self.put_node(h);
                self.note_node(h, false, true);
            }
        }
        Ok(())
    }

    /// Removes nodes and all their incident edges atomically: every ID must exist and appear
    /// once, otherwise nothing changes (first error in input order: `NodeNotFound`, then
    /// `DuplicateNode`).
    pub fn remove_nodes<I, S>(&mut self, ids: I) -> Result<()>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let ids: Vec<S> = ids.into_iter().collect();
        let known = self
            .lineage
            .symbols
            .lookup_many(ids.iter().map(AsRef::as_ref));
        let mut handles = Vec::with_capacity(ids.len());
        let mut first_error = None;
        for (id, h) in ids.iter().zip(&known) {
            match h.filter(|&h| self.state.contains(h)) {
                Some(h) => handles.push(h),
                None => {
                    first_error = Some(Error::NodeNotFound(id.as_ref().into()));
                    break;
                }
            }
        }
        if let Some(d) = first_duplicate(handles.iter().map(|&h| (h, 0))) {
            return Err(Error::DuplicateNode(ids[d].as_ref().into()));
        }
        if let Some(e) = first_error {
            return Err(e);
        }
        for id in &ids {
            self.remove_node(id.as_ref())
                .expect("validated node removal cannot fail");
        }
        Ok(())
    }

    /// Removes edges atomically: every edge must exist and appear once (for undirected graphs
    /// in either orientation), otherwise nothing changes (first error in input order:
    /// `NodeNotFound`, `EdgeNotFound`, then `DuplicateEdge`).
    pub fn remove_edges<I, S>(&mut self, edges: I) -> Result<()>
    where
        I: IntoIterator<Item = (S, S)>,
        S: AsRef<str>,
    {
        let edges: Vec<(S, S)> = edges.into_iter().collect();
        let resolved =
            self.resolve_existing_edges(edges.iter().map(|(u, v)| (u.as_ref(), v.as_ref())))?;
        let names = self.lineage.symbols.view();
        for (hu, hv, w) in resolved {
            self.unlink(hu, hv, &names);
            self.state.edge_count -= 1;
            let key = self.key(hu, hv);
            self.note_edge(key, Some(w), None);
        }
        Ok(())
    }

    /// Changes the weights of existing edges atomically: every edge must exist and appear once,
    /// otherwise nothing changes (same error rules as [`Graph::remove_edges`]).
    pub fn set_weights<I, S>(&mut self, edges: I) -> Result<()>
    where
        I: IntoIterator<Item = (S, S, u64)>,
        S: AsRef<str>,
    {
        let edges: Vec<(S, S, u64)> = edges.into_iter().collect();
        let resolved =
            self.resolve_existing_edges(edges.iter().map(|(u, v, _)| (u.as_ref(), v.as_ref())))?;
        let names = self.lineage.symbols.view();
        for ((hu, hv, old), (_, _, weight)) in resolved.into_iter().zip(&edges) {
            self.reweigh(hu, hv, *weight, &names);
            let key = self.key(hu, hv);
            self.note_edge(key, Some(old), Some(*weight));
        }
        Ok(())
    }

    /// Resolves a batch of existing edges to `(u, v, current weight)`, reporting the first
    /// error in input order (unknown endpoint, missing edge, then a duplicate of an earlier
    /// edge).
    fn resolve_existing_edges<'a>(
        &self,
        edges: impl Iterator<Item = (&'a str, &'a str)> + Clone,
    ) -> Result<Vec<(Handle, Handle, u64)>> {
        let names = self.lineage.symbols.view();
        let known = self
            .lineage
            .symbols
            .lookup_many(edges.clone().flat_map(|(u, v)| [u, v]));
        let present = |h: &Option<Handle>| h.filter(|&h| self.state.contains(h));
        let mut resolved = Vec::new();
        let mut first_error = None;
        for (i, (u, v)) in edges.clone().enumerate() {
            let (Some(hu), Some(hv)) = (present(&known[2 * i]), present(&known[2 * i + 1])) else {
                let missing = if present(&known[2 * i]).is_none() {
                    u
                } else {
                    v
                };
                first_error = Some(Error::NodeNotFound(missing.into()));
                break;
            };
            match self.state.edge_weight(hu, hv, &names) {
                Some(w) => resolved.push((hu, hv, w)),
                None => {
                    first_error = Some(Error::EdgeNotFound(u.into(), v.into()));
                    break;
                }
            }
        }
        if let Some(d) = first_duplicate(resolved.iter().map(|&(u, v, _)| self.key(u, v))) {
            let (u, v) = edges
                .clone()
                .nth(d)
                .expect("duplicate position is in range");
            return Err(Error::DuplicateEdge(u.into(), v.into()));
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(resolved),
        }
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
    /// batch (either orientation for undirected graphs) are rejected before any change: unknown
    /// endpoints and existing edges are reported in input order, then duplicates. Buckets touched
    /// by the batch are rebuilt once per node.
    pub fn add_edges<I, S>(&mut self, edges: I) -> Result<()>
    where
        I: IntoIterator<Item = (S, S, u64)>,
        S: AsRef<str>,
    {
        let edges: Vec<(S, S, u64)> = edges.into_iter().collect();
        if edges.is_empty() {
            return Ok(());
        }
        let names = self.lineage.symbols.view();
        let known = self
            .lineage
            .symbols
            .lookup_many(edges.iter().flat_map(|(u, v, _)| [u.as_ref(), v.as_ref()]));
        let present = |h: &Option<Handle>| h.filter(|&h| self.state.contains(h));
        // Without any edge in the version, no edge can already exist.
        let check_existing = self.state.edge_count > 0;
        let mut resolved: Vec<(Handle, Handle, u64)> = Vec::with_capacity(edges.len());
        let mut first_error = None;
        for (i, (u, v, w)) in edges.iter().enumerate() {
            let (Some(hu), Some(hv)) = (present(&known[2 * i]), present(&known[2 * i + 1])) else {
                let missing = if present(&known[2 * i]).is_none() {
                    u
                } else {
                    v
                };
                first_error = Some(Error::NodeNotFound(missing.as_ref().into()));
                break;
            };
            if check_existing && self.state.edge_weight(hu, hv, &names).is_some() {
                first_error = Some(Error::EdgeExists(u.as_ref().into(), v.as_ref().into()));
                break;
            }
            resolved.push((hu, hv, *w));
        }
        drop(known);
        // A duplicate among the edges before the first other error comes earlier in input order.
        if let Some(d) = first_duplicate(resolved.iter().map(|&(u, v, _)| self.key(u, v))) {
            let (u, v, _) = &edges[d];
            return Err(Error::DuplicateEdge(u.as_ref().into(), v.as_ref().into()));
        }
        if let Some(e) = first_error {
            return Err(e);
        }
        let order = self.neighbor_order(resolved.len());
        let plan = self.plan_links(&resolved, &order, &names);
        self.apply_links(&plan, &order, &names);
        self.state.edge_count += resolved.len();
        for &(hu, hv, w) in &resolved {
            self.state.weight_bound = self.state.weight_bound.max(w);
            let key = self.key(hu, hv);
            self.note_edge(key, None, Some(w));
        }
        Ok(())
    }

    /// How a batch of `k` edges orders neighbors: the lineage's ID-rank table when it already
    /// covers this version or the batch is large enough to amortize computing it (`O(n log n)`,
    /// cached), otherwise direct ID comparison.
    fn neighbor_order(&self, k: usize) -> NeighborOrder {
        let compute = k.saturating_mul(4) >= self.state.bound;
        match self.lineage.symbols.ranks(self.state.bound, compute) {
            Some(ranks) => NeighborOrder::Ranks(ranks),
            None => NeighborOrder::Names,
        }
    }

    /// Bucket entries `(owner, incoming bucket?, entry)` for `edges` (free of duplicates),
    /// grouped by bucket and sorted by neighbor ID within each group.
    fn plan_links(
        &self,
        edges: &[(Handle, Handle, u64)],
        order: &NeighborOrder,
        names: &NamesView,
    ) -> Vec<(Handle, bool, Adj)> {
        let directed = self.lineage.directed;
        let mut entries: Vec<(Handle, bool, Adj)> = Vec::with_capacity(edges.len() * 2);
        for &(u, v, w) in edges {
            entries.push((u, false, Adj::new(v, w)));
            if directed {
                entries.push((v, true, Adj::new(u, w)));
            } else if u != v {
                entries.push((v, false, Adj::new(u, w)));
            }
        }
        match order {
            NeighborOrder::Ranks(ranks) if entries.len() * 4 >= self.state.bound => {
                // Counting sort by bucket, then a small sort inside each bucket.
                let slot = |o: Handle, incoming: bool| 2 * o as usize + usize::from(incoming);
                let mut starts = vec![0usize; 2 * self.state.bound + 1];
                for &(o, incoming, _) in &entries {
                    starts[slot(o, incoming) + 1] += 1;
                }
                for i in 1..starts.len() {
                    starts[i] += starts[i - 1];
                }
                let mut next = starts.clone();
                let mut sorted = vec![(0, false, Adj::new(0, 0)); entries.len()];
                for e in entries {
                    let s = slot(e.0, e.1);
                    sorted[next[s]] = e;
                    next[s] += 1;
                }
                for s in 0..starts.len() - 1 {
                    if starts[s + 1] - starts[s] > 1 {
                        sorted[starts[s]..starts[s + 1]]
                            .sort_unstable_by_key(|e| ranks[e.2.node as usize]);
                    }
                }
                entries = sorted;
            }
            NeighborOrder::Ranks(ranks) => {
                entries.sort_unstable_by_key(|&(o, incoming, a)| {
                    (o, incoming, ranks[a.node as usize])
                });
            }
            NeighborOrder::Names => {
                entries.sort_unstable_by(|x, y| {
                    (x.0, x.1)
                        .cmp(&(y.0, y.1))
                        .then_with(|| names.get(x.2.node).cmp(names.get(y.2.node)))
                });
            }
        }
        debug_assert!(
            entries
                .windows(2)
                .all(|p| (p[0].0, p[0].1, p[0].2.node) != (p[1].0, p[1].1, p[1].2.node)),
            "duplicates are rejected before planning"
        );
        entries
    }

    /// Merges planned entries into their buckets, one rebuild per touched bucket.
    fn apply_links(
        &mut self,
        plan: &[(Handle, bool, Adj)],
        order: &NeighborOrder,
        names: &NamesView,
    ) {
        let before = |x: Handle, y: Handle| match order {
            NeighborOrder::Ranks(ranks) => ranks[x as usize] < ranks[y as usize],
            NeighborOrder::Names => names.get(x) < names.get(y),
        };
        let mut i = 0;
        while i < plan.len() {
            let (owner, incoming) = (plan[i].0, plan[i].1);
            let mut j = i + 1;
            while j < plan.len() && plan[j].0 == owner && plan[j].1 == incoming {
                j += 1;
            }
            let fresh = &plan[i..j];
            self.update_entry(owner, |e, st| {
                let b = if incoming { &mut e.inc } else { &mut e.out };
                let merged: Bucket = if b.is_empty() {
                    fresh.iter().map(|f| f.2).collect()
                } else {
                    let mut out = Vec::with_capacity(b.len() + fresh.len());
                    let (mut x, mut y) = (0, 0);
                    while x < b.len() && y < fresh.len() {
                        if before(b[x].node, fresh[y].2.node) {
                            out.push(b[x]);
                            x += 1;
                        } else {
                            out.push(fresh[y].2);
                            y += 1;
                        }
                    }
                    out.extend_from_slice(&b[x..]);
                    out.extend(fresh[y..].iter().map(|f| f.2));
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
        self.reweigh(hu, hv, weight, &names);
        let key = self.key(hu, hv);
        self.note_edge(key, Some(old), Some(weight));
        Ok(())
    }

    /// Rewrites the weight of an existing edge in both adjacency directions.
    fn reweigh(&mut self, hu: Handle, hv: Handle, weight: u64, names: &NamesView) {
        self.bucket_reweigh(hu, hv, weight, false, names);
        if self.lineage.directed {
            self.bucket_reweigh(hv, hu, weight, true, names);
        } else if hu != hv {
            self.bucket_reweigh(hv, hu, weight, false, names);
        }
        self.state.weight_bound = self.state.weight_bound.max(weight);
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
                digest: OnceLock::new(),
                frozen: OnceLock::new(),
            }),
        }
    }
}

pub(crate) struct SnapshotInner {
    pub(crate) lineage: Arc<Lineage>,
    pub(crate) meta: Arc<VersionMeta>,
    pub(crate) state: GraphState,
    /// Content digest, computed on first request.
    digest: OnceLock<[u8; 32]>,
    /// Dense adjacency for the algorithm library, built on first use.
    frozen: OnceLock<Arc<Frozen>>,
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

    /// Dense adjacency in ID order for the algorithm library, built in `O(n log n + m)` on first
    /// use and kept until the snapshot is dropped.
    pub(crate) fn frozen(&self) -> Arc<Frozen> {
        self.inner
            .frozen
            .get_or_init(|| Arc::new(Frozen::build(self)))
            .clone()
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

    /// Changes of node `id` along the history of this version, oldest first: one
    /// `(version_id, present_before, present_after)` entry per commit that added or removed it.
    /// Content present in the root version counts as added by the root commit. Empty when the
    /// node never existed on this history. `O(depth · log k)` for commits of `k` changes.
    ///
    /// ```
    /// use chronograph_core::Graph;
    ///
    /// let mut g = Graph::directed();
    /// g.add_node("a")?;
    /// let v1 = g.commit("add a");
    /// g.remove_node("a")?;
    /// g.commit("remove a");
    /// g.add_node("a")?;
    /// let v3 = g.commit("add a again");
    /// let events: Vec<(bool, bool)> = v3.node_history("a").iter().map(|e| (e.1, e.2)).collect();
    /// assert_eq!(events, [(false, true), (true, false), (false, true)]);
    /// assert_eq!(v3.node_history("a")[0].0, v1.version_id());
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn node_history(&self, id: &str) -> Vec<(VersionId, bool, bool)> {
        let Some(h) = self.inner.lineage.symbols.lookup(id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut cur = Some(&*self.inner.meta);
        let mut root = &*self.inner.meta;
        while let Some(meta) = cur {
            if let Ok(i) = meta.delta.nodes.binary_search_by_key(&h, |c| c.node) {
                let c = meta.delta.nodes[i];
                out.push((meta.id(), c.before, c.after));
            }
            root = meta;
            cur = meta.parent.as_deref();
        }
        // The value at the root: before the oldest change, or the current one if none.
        let at_root = out.last().map_or(self.inner.state.contains(h), |e| e.1);
        if at_root {
            out.push((root.id(), false, true));
        }
        out.reverse();
        out
    }

    /// Changes of edge `(u, v)` along the history of this version, oldest first: one
    /// `(version_id, weight_before, weight_after)` entry per commit that added, removed or
    /// reweighted it (`None` = absent); an edge present in the root version counts as added by
    /// the root commit. For undirected graphs `(u, v)` and `(v, u)` are the same edge. Empty
    /// when the edge never existed on this history. `O(depth · log k)`.
    ///
    /// ```
    /// use chronograph_core::Graph;
    ///
    /// let mut g = Graph::undirected();
    /// g.add_nodes(["a", "b"])?;
    /// g.add_edge("a", "b", 4)?;
    /// g.commit("link");
    /// g.set_weight("b", "a", 9)?;
    /// let v2 = g.commit("slower");
    /// let weights: Vec<_> = v2.edge_history("b", "a").iter().map(|e| (e.1, e.2)).collect();
    /// assert_eq!(weights, [(None, Some(4)), (Some(4), Some(9))]);
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn edge_history(&self, u: &str, v: &str) -> Vec<(VersionId, Option<u64>, Option<u64>)> {
        let symbols = &self.inner.lineage.symbols;
        let (Some(hu), Some(hv)) = (symbols.lookup(u), symbols.lookup(v)) else {
            return Vec::new();
        };
        let key = if self.is_directed() || hu <= hv {
            (hu, hv)
        } else {
            (hv, hu)
        };
        let mut out = Vec::new();
        let mut cur = Some(&*self.inner.meta);
        let mut root = &*self.inner.meta;
        while let Some(meta) = cur {
            if let Ok(i) = meta.delta.edges.binary_search_by_key(&key, |c| (c.u, c.v)) {
                let c = meta.delta.edges[i];
                out.push((meta.id(), c.before, c.after));
            }
            root = meta;
            cur = meta.parent.as_deref();
        }
        let at_root = match out.last() {
            Some(e) => e.1,
            None => self.inner.state.edge_weight(hu, hv, &self.names()),
        };
        if let Some(w) = at_root {
            out.push((root.id(), None, Some(w)));
        }
        out.reverse();
        out
    }

    /// SHA-256 digest of the logical content: directedness, node IDs and edges with weights in
    /// a canonical encoding (documented in `docs/format.md`). The commit message, version IDs
    /// and lineage are not part of it, so equal content gives equal digests across lineages
    /// and processes, and different content gives different digests (barring a SHA-256
    /// collision). Computed once per snapshot in `O(n log n + m)`, then cached.
    ///
    /// ```
    /// use chronograph_core::{Graph, Snapshot};
    ///
    /// let mut g = Graph::undirected();
    /// g.add_nodes(["a", "b"])?;
    /// g.add_edge("a", "b", 1)?;
    /// let v1 = g.commit("v1");
    /// let copy = Snapshot::from_bytes(&v1.to_bytes())?;
    /// assert_eq!(copy.content_digest(), v1.content_digest());
    /// g.set_weight("a", "b", 2)?;
    /// assert_ne!(g.commit("v2").content_digest(), v1.content_digest());
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn content_digest(&self) -> [u8; 32] {
        *self.inner.digest.get_or_init(|| {
            let mut h = Sha256::new();
            h.update(b"chronograph-content-v1\0");
            h.update(&[u8::from(self.is_directed())]);
            let put = |h: &mut Sha256, bytes: &[u8]| {
                h.update(&(bytes.len() as u64).to_le_bytes());
                h.update(bytes);
            };
            let nodes = self.nodes();
            h.update(&(nodes.len() as u64).to_le_bytes());
            for n in &nodes {
                put(&mut h, n.as_bytes());
            }
            let edges = self.edges();
            h.update(&(edges.len() as u64).to_le_bytes());
            for (u, v, w) in &edges {
                put(&mut h, u.as_bytes());
                put(&mut h, v.as_bytes());
                h.update(&w.to_le_bytes());
            }
            h.finish()
        })
    }

    /// [`Snapshot::content_digest`] as 64 lowercase hexadecimal characters.
    pub fn content_digest_hex(&self) -> String {
        hex(&self.content_digest())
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

    /// Number of incoming arcs (same as [`Snapshot::out_degree`] if undirected; a self-loop
    /// counts once).
    pub fn in_degree(&self, u: &str) -> Result<usize> {
        let h = self.resolve(u)?;
        Ok(if self.is_directed() {
            self.inner.state.inc(h).len()
        } else {
            self.inner.state.out(h).len()
        })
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

#[cfg(test)]
mod batch_tests {
    use super::{first_duplicate, radix_sort};

    #[test]
    fn radix_sort_matches_a_stable_comparison_sort() {
        let mut s = 7u64;
        let mut next = || {
            s = s
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            s
        };
        for (n, mask) in [
            (10, u64::MAX),
            (5_000, u64::MAX),
            (20_000, 0xFFFF_0000_FFFF),
            (9_000, 0xFF),
        ] {
            let mut items: Vec<(u64, u32)> = (0..n).map(|i| (next() & mask, i as u32)).collect();
            let mut expected = items.clone();
            expected.sort_by_key(|&(k, _)| k); // stable: equal keys keep input order
            radix_sort(&mut items);
            assert_eq!(items, expected, "n = {n}");
        }
    }

    #[test]
    fn first_duplicate_reports_the_earliest_repeat() {
        assert_eq!(first_duplicate([(1, 2), (3, 4)].into_iter()), None);
        assert_eq!(
            first_duplicate([(1, 2), (3, 4), (1, 2), (3, 4)].into_iter()),
            Some(2)
        );
        assert_eq!(
            first_duplicate([(5, 5), (1, 2), (1, 2), (5, 5)].into_iter()),
            Some(2)
        );
        let many: Vec<(u32, u32)> = (0..10_000).map(|i| (i % 7_000, i / 7_000)).collect();
        assert_eq!(first_duplicate(many.iter().copied()), None);
        let mut repeated = many.clone();
        repeated.push(many[123]);
        repeated.push(many[5]);
        assert_eq!(first_duplicate(repeated.into_iter()), Some(10_000));
    }
}
