//! Mutable workspaces ([`Graph`]) and immutable versions ([`Snapshot`]).
//!
//! Storage layout: a persistent trie ([`crate::pvec`]) maps node handles to a node entry with
//! two independently shared adjacency buckets (`out` and `inc`; undirected graphs only use
//! `out`). Buckets are sorted by the neighbor's external ID in UTF-8 byte order, so every
//! traversal sees neighbors in that order without sorting; long buckets are chunked into
//! blocks ([`crate::adjacency`]). An edit copies the trie path to the touched node entries and
//! rebuilds only the touched buckets (`O(degree)` for a flat bucket, the touched blocks and the
//! block list for a chunked one); every other node entry, bucket and block stays shared with
//! the parent version.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::adjacency::BucketOp;
pub(crate) use crate::adjacency::{Adj, Bucket, Neighbors, bucket_find};
use crate::algorithms::frozen::{Frozen, Rows};
use crate::attrs::{Attrs, Value, check_value, empty_attrs};
use crate::cancel::{self, Large, Ticker};
use crate::error::{AttrTarget, Error, Result};
use crate::lookup::{self, Kind, Lookups};
use crate::once::Once;
use crate::pvec::{CopyStats, PVec, Slot};
use crate::resolve::Times;
use crate::sha256::{Sha256, hex};
use crate::slots::{NodeRanks, PerNode, Slots};
use crate::symbols::{Claims, Handle, MAX_HANDLES, NamesView, SymbolTable, pair};
use crate::version::{
    CommitDelta, EdgeAttrChange, EdgeChange, Lineage, NodeAttrChange, NodeChange, Own, Tentative,
    VersionId, VersionMeta, is_descendant, kept_beyond, walk_back,
};

/// Neighbor order used while merging a batch of edges into buckets (UTF-8 order of IDs, either
/// through the lineage's rank table or by direct comparison).
enum NeighborOrder {
    Ranks(Arc<[u32]>),
    Names,
}

/// Position (in input order) of the first key equal to an earlier key, if any. Sorting instead
/// of hashing keeps this linear (radix sort) with no input-dependent hash collisions.
fn first_duplicate(keys: impl Iterator<Item = (Handle, Handle)>) -> Option<usize> {
    let mut tagged = tag_positions(keys.enumerate());
    radix_sort(&mut tagged);
    earliest_repeat(&tagged)
}

/// Each key packed into a `u64`, tagged with its input position. Positions are full `usize`s:
/// a batch can hold more than 2^32 edges.
fn tag_positions(keys: impl Iterator<Item = (usize, (Handle, Handle))>) -> Vec<(u64, usize)> {
    keys.map(|(i, (a, b))| ((u64::from(a) << 32) | u64::from(b), i))
        .collect()
}

/// The position of the earliest repeat in tagged keys sorted by key, with equal keys in
/// position order.
fn earliest_repeat(sorted: &[(u64, usize)]) -> Option<usize> {
    sorted
        .windows(2)
        .filter(|w| w[0].0 == w[1].0)
        .map(|w| w[1].1)
        .min()
}

/// Stable LSD radix sort by the `u64` key (16-bit digits; digits equal across all keys are
/// skipped). Small inputs use a comparison sort. Equal keys keep their input order.
fn radix_sort(items: &mut Vec<(u64, usize)>) {
    if items.len() < 4096 {
        items.sort_unstable();
        return;
    }
    let mut buffer = vec![(0u64, 0usize); items.len()];
    let (mut low, mut high) = (u64::MAX, 0u64);
    for &(k, _) in items.iter() {
        low &= k;
        high |= k;
    }
    for shift in (0..64).step_by(16) {
        if (low >> shift) & 0xFFFF == (high >> shift) & 0xFFFF {
            continue; // every key has the same digit here
        }
        cancel::poll_by(items.len());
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

/// New nodes of an empty version are built bottom-up in one dense pass only when their largest
/// handle is below `DENSE_BUILD_FACTOR` times their number, so the pass stays proportional to the
/// batch; sparser batches are inserted by path copying. Likewise, ranking all handles of a version
/// is worth it only if at least one in `DENSE_BUILD_FACTOR` is a node of it.
const DENSE_BUILD_FACTOR: usize = 4;

/// Most nodes one version can hold. A lineage interns up to `MAX_HANDLES` (`2^32 − 1`) distinct
/// IDs, but the snapshot format stores fewer than `2^32 − 1` nodes, so that every version can be
/// serialized and read back.
pub(crate) const MAX_LIVE_NODES: usize = MAX_HANDLES - 1;

/// Whether a version holding `live` nodes can take `more` (the limit shared by edits and the
/// snapshot decoder).
pub(crate) fn live_nodes_fit(live: usize, more: usize) -> bool {
    live.checked_add(more).is_some_and(|n| n <= MAX_LIVE_NODES)
}

/// The items of a batch, which the caller may compute one by one.
fn collected<T>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    let items = items.into_iter();
    if !cancel::watched() {
        return items.collect();
    }
    let ticker = Ticker::new();
    items.inspect(|_| ticker.tick()).collect()
}

/// Per-node storage. `inc` is unused (always empty) for undirected graphs. A vacant slot of the
/// node trie holds the marker of [`Bucket::vacant`] in `out`: the buckets leave no spare value
/// for an `Option` tag, which would add 8 bytes to every slot.
#[derive(Clone)]
pub(crate) struct NodeEntry {
    pub(crate) out: Bucket,
    pub(crate) inc: Bucket,
}

const _: () = assert!(std::mem::size_of::<NodeEntry>() == 2 * std::mem::size_of::<Bucket>());

impl NodeEntry {
    fn empty() -> Self {
        NodeEntry {
            out: Bucket::empty(),
            inc: Bucket::empty(),
        }
    }
}

impl Slot for NodeEntry {
    fn vacant() -> Self {
        NodeEntry {
            out: Bucket::vacant(),
            inc: Bucket::vacant(),
        }
    }

    #[inline]
    fn is_vacant(&self) -> bool {
        self.out.is_vacant()
    }
}

/// Attributes of the edges whose canonical key starts with one handle: `(second handle,
/// attributes)` sorted by handle. Rebuilt on change and shared otherwise, like adjacency buckets.
pub(crate) type EdgeAttrBucket = Arc<[(Handle, Arc<Attrs>)]>;

/// Node entries per leaf of the node trie. A node entry is 32 bytes, so a leaf of 8 entries
/// (272 bytes) is about as large as a branch of 32 pointers (280 bytes): an edit copies it
/// instead of a 1,040-byte leaf of 32 entries, and the trie is at most one level deeper
/// (decision 63).
pub(crate) const NODE_LEAF: usize = 8;

/// The node trie: node handle → entry with the node's adjacency buckets.
pub(crate) type NodeTrie = PVec<NodeEntry, NODE_LEAF>;

/// Logical graph content of one version.
#[derive(Clone, Default)]
pub(crate) struct GraphState {
    pub(crate) nodes: NodeTrie,
    pub(crate) edge_count: usize,
    /// One past the largest handle ever stored (dense algorithm arrays use this length).
    pub(crate) bound: usize,
    /// Upper bound on every edge weight stored in this version: the largest weight ever written
    /// on its history. Like `bound`, it never decreases from an ancestor to a descendant.
    pub(crate) weight_bound: u64,
    /// Node attributes by handle; nodes without attributes have no entry (never an empty map).
    pub(crate) node_attrs: PVec<Option<Arc<Attrs>>>,
    /// Edge attributes by the first handle of the canonical edge key; owners without any edge
    /// attributes have no entry.
    pub(crate) edge_attrs: PVec<Option<EdgeAttrBucket>>,
    /// Which blank nodes occur other than as nodes, for the next SPARQL update that has to know. It
    /// describes this version or an earlier one.
    pub(crate) places: Option<Arc<crate::sparql::places::Places>>,
    /// The indexes of attributes that lookups have asked for so far (see [`crate::lookup`]).
    pub(crate) lookups: Lookups,
}

impl GraphState {
    pub(crate) fn find(&self, symbols: &SymbolTable, id: &str) -> Option<Handle> {
        symbols.lookup(id).filter(|&h| self.contains(h))
    }

    /// Attributes of node `h`, if it has any.
    #[inline]
    pub(crate) fn node_attr_map(&self, h: Handle) -> Option<&Arc<Attrs>> {
        self.node_attrs.get(h as usize).and_then(Option::as_ref)
    }

    /// Attributes of the edge with canonical key `key`, if it has any.
    pub(crate) fn edge_attr_map(&self, key: (Handle, Handle)) -> Option<&Arc<Attrs>> {
        edge_attrs_to(self.edge_attr_bucket(key.0)?, key.1)
    }

    /// Attributes of the edges whose canonical key begins with `h`, if one of them has any.
    #[inline]
    pub(crate) fn edge_attr_bucket(&self, h: Handle) -> Option<&EdgeAttrBucket> {
        self.edge_attrs.get(h as usize)?.as_ref()
    }

    /// Whether any node or edge of this version has an attribute.
    #[inline]
    pub(crate) fn has_attributes(&self) -> bool {
        self.node_attrs.len() > 0 || self.edge_attrs.len() > 0
    }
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
        self.nodes.get(h as usize)
    }

    #[inline]
    pub(crate) fn contains(&self, h: Handle) -> bool {
        self.entry(h).is_some()
    }

    /// Whether `h` has neither edges nor attributes.
    pub(crate) fn is_alone(&self, h: Handle) -> bool {
        let edges = self.out(h).len() + self.inc(h).len();
        edges == 0 && self.node_attr_map(h).is_none()
    }

    /// Outgoing arcs (directed) or incident edges (undirected), sorted by neighbor ID.
    #[inline]
    pub(crate) fn out(&self, h: Handle) -> Neighbors<'_> {
        self.entry(h).map_or(Neighbors::EMPTY, |e| e.out.view())
    }

    #[inline]
    pub(crate) fn inc(&self, h: Handle) -> Neighbors<'_> {
        self.entry(h).map_or(Neighbors::EMPTY, |e| e.inc.view())
    }

    pub(crate) fn edge_weight(&self, u: Handle, v: Handle, names: &NamesView) -> Option<u64> {
        let b = self.entry(u)?.out.view();
        bucket_find(b, v, names).ok().map(|i| b[i].weight())
    }

    pub(crate) fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// The nodes in ID order. `O(n log n)` comparisons on every call, of integer ranks
    /// instead of IDs when a rank table is available.
    pub(crate) fn sorted_nodes(&self, symbols: &SymbolTable, names: &NamesView) -> Vec<Handle> {
        self.sorted_by(self.ranks(symbols, true), names)
    }

    /// [`GraphState::sorted_nodes`] with the rank table `ranks`, if there is one.
    pub(crate) fn sorted_by(&self, ranks: Option<Arc<[u32]>>, names: &NamesView) -> Vec<Handle> {
        let mut nodes: Vec<Handle> = self.nodes.iter().map(|(h, _)| h as Handle).collect();
        match ranks {
            Some(ranks) => {
                cancel::sort_by(&mut nodes, |&a, &b| {
                    #[cfg(test)]
                    work::add(&work::RANK_COMPARISONS, 1);
                    ranks[a as usize].cmp(&ranks[b as usize])
                });
            }
            None => cancel::sort_by(&mut nodes, |&a, &b| names.get(a).cmp(names.get(b))),
        }
        nodes
    }

    /// Whether so many of the handles below `bound` are nodes of this version that it pays to go
    /// through all of them.
    pub(crate) fn is_dense(&self) -> bool {
        self.bound <= self.node_count().saturating_mul(DENSE_BUILD_FACTOR)
    }

    /// The lineage's ID-rank table ([`SymbolTable::ranks`]) if it covers this version. If not and
    /// `compute` is set, the table is extended, unless most handles it would rank are no nodes of
    /// this version (as on a small branch after a sibling interned many IDs): then the caller
    /// orders the nodes by comparing their IDs.
    pub(crate) fn ranks(&self, symbols: &SymbolTable, compute: bool) -> Option<Arc<[u32]>> {
        symbols.ranks(self.bound, compute && self.is_dense())
    }
}

/// Attributes of the edge of a bucket whose canonical key ends with `h`, if it has any.
#[inline]
pub(crate) fn edge_attrs_to(bucket: &EdgeAttrBucket, h: Handle) -> Option<&Arc<Attrs>> {
    let i = bucket
        .binary_search_by_key(&h, |e| {
            #[cfg(test)]
            work::add(&work::ATTRIBUTE_MAPS_COMPARED, 1);
            e.0
        })
        .ok()?;
    Some(&bucket[i].1)
}

/// Copy-on-write counters for graph storage edits in one workspace (diagnostics).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorageStats {
    /// Shared trie nodes copied by path copying.
    pub trie_nodes_copied: u64,
    /// Trie nodes allocated for previously empty regions, including the new roots of a trie
    /// that grows a level.
    pub trie_nodes_created: u64,
    /// Adjacency bucket replacements, including a switch to the shared empty array.
    /// See `bucket_entries_written` for the number of entries written to new arrays.
    pub buckets_rebuilt: u64,
    /// Adjacency entries written into new arrays: a flat bucket's whole array, a chunked
    /// bucket's rewritten blocks only.
    pub bucket_entries_written: u64,
}

#[cfg(test)]
pub(crate) use tests::work;

/// Key of a node attribute change.
type NodeAttrKey = (Handle, Arc<str>);
/// Key of an edge attribute change: canonical edge key and attribute key.
type EdgeAttrKey = ((Handle, Handle), Arc<str>);
/// First `before` and last `after` of one attribute (`None` = unset).
type AttrSpan = (Option<Value>, Option<Value>);

/// See [`Pending::absorb`].
fn absorb<K: Eq + std::hash::Hash, V>(
    earlier: &mut HashMap<K, (V, V)>,
    mut later: HashMap<K, (V, V)>,
) {
    if earlier.len() < later.len() {
        for (key, change) in std::mem::take(earlier) {
            match later.entry(key) {
                Entry::Occupied(mut e) => e.get_mut().0 = change.0,
                Entry::Vacant(e) => {
                    e.insert(change);
                }
            }
        }
        *earlier = later;
        return;
    }
    for (key, change) in later {
        match earlier.entry(key) {
            Entry::Occupied(mut e) => e.get_mut().1 = change.1,
            Entry::Vacant(e) => {
                e.insert(change);
            }
        }
    }
}

/// Normalized pending changes: first `before`, last `after` per key.
#[derive(Clone, Default)]
struct Pending {
    nodes: HashMap<Handle, (bool, bool)>,
    edges: HashMap<(Handle, Handle), (Option<u64>, Option<u64>)>,
    node_attrs: HashMap<NodeAttrKey, AttrSpan>,
    edge_attrs: HashMap<EdgeAttrKey, AttrSpan>,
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

    fn node_attr(&mut self, key: NodeAttrKey, before: Option<Value>, after: Option<Value>) {
        match self.node_attrs.get_mut(&key) {
            Some(e) => e.1 = after,
            None => {
                self.node_attrs.insert(key, (before, after));
            }
        }
    }

    fn edge_attr(&mut self, key: EdgeAttrKey, before: Option<Value>, after: Option<Value>) {
        match self.edge_attrs.get_mut(&key) {
            Some(e) => e.1 = after,
            None => {
                self.edge_attrs.insert(key, (before, after));
            }
        }
    }

    /// Records the changes of `later`, which were made after the ones recorded here (first
    /// `before`, last `after` per key). `O(entries)` of the smaller of the two, for each kind.
    fn absorb(&mut self, later: Pending) {
        #[cfg(test)]
        work::add(
            &work::PENDING_ENTRIES_MOVED,
            later.nodes.len() + later.edges.len() + later.node_attrs.len() + later.edge_attrs.len(),
        );
        absorb(&mut self.nodes, later.nodes);
        absorb(&mut self.edges, later.edges);
        absorb(&mut self.node_attrs, later.node_attrs);
        absorb(&mut self.edge_attrs, later.edge_attrs);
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
        let mut node_attrs: Vec<NodeAttrChange> = self
            .node_attrs
            .into_iter()
            .filter(|(_, (b, a))| b != a)
            .map(|((node, key), (before, after))| NodeAttrChange {
                node,
                key,
                before,
                after,
            })
            .collect();
        node_attrs.sort_unstable_by(|x, y| (x.node, &x.key).cmp(&(y.node, &y.key)));
        let mut edge_attrs: Vec<EdgeAttrChange> = self
            .edge_attrs
            .into_iter()
            .filter(|(_, (b, a))| b != a)
            .map(|(((u, v), key), (before, after))| EdgeAttrChange {
                u,
                v,
                key,
                before,
                after,
            })
            .collect();
        edge_attrs.sort_unstable_by(|x, y| (x.u, x.v, &x.key).cmp(&(y.u, y.v, &y.key)));
        CommitDelta::new(nodes, edges, node_attrs, edge_attrs)
    }
}

/// The attribute assignments of a batch, given by their positions in the input. Names are
/// interned, so the maps that a batch writes share one string per name.
struct AttrPlan<'a> {
    names: Vec<Arc<str>>,
    known: HashMap<&'a str, usize>,
    /// Per assignment, its name's position in `names`.
    name_of: Vec<usize>,
    /// Per assignment, the node or edge packed into a `u64`, and its position.
    order: Vec<(u64, usize)>,
}

impl<'a> AttrPlan<'a> {
    fn new(len: usize) -> AttrPlan<'a> {
        AttrPlan {
            names: Vec::new(),
            known: HashMap::new(),
            name_of: Vec::with_capacity(len),
            order: Vec::with_capacity(len),
        }
    }

    /// Adds the next assignment of the input.
    fn push(&mut self, (a, b): (Handle, Handle), name: &'a str) {
        let next = self.names.len();
        let number = *self.known.entry(name).or_insert(next);
        if number == next {
            self.names.push(name.into());
        }
        let target = (u64::from(a) << 32) | u64::from(b);
        self.order.push((target, self.name_of.len()));
        self.name_of.push(number);
    }

    /// Orders the assignments by node or edge, and those of one as in the input. Returns the
    /// position of the first assignment that repeats an earlier one, if any.
    fn sort(&mut self) -> Option<usize> {
        let ticker = Ticker::new();
        radix_sort(&mut self.order);
        let mut first = None;
        let mut names: Vec<(usize, usize)> = Vec::new();
        for group in self.order.chunk_by(|a, b| a.0 == b.0) {
            ticker.tick();
            names.clear();
            names.extend(group.iter().map(|&(_, i)| (self.name_of[i], i)));
            names.sort_unstable();
            let repeated = names.windows(2).filter(|w| w[0].0 == w[1].0);
            first = repeated.map(|w| w[1].1).chain(first).min();
        }
        first
    }

    fn name(&self, i: usize) -> &Arc<str> {
        &self.names[self.name_of[i]]
    }
}

/// An edge with its weight and attributes: (u, v, weight, attributes).
pub type AttributedEdge = (Arc<str>, Arc<str>, u64, Arc<Attrs>);

/// How an error names a node.
pub(crate) fn node_target(id: &str) -> AttrTarget {
    AttrTarget::Node(id.to_string())
}

/// How an error names an edge.
pub(crate) fn edge_target(u: &str, v: &str) -> AttrTarget {
    AttrTarget::Edge(u.to_string(), v.to_string())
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
    pub(crate) lineage: Arc<Lineage>,
    parent: Option<Arc<VersionMeta>>,
    pub(crate) state: GraphState,
    /// `None` for a workspace without parent (nothing to diff against).
    pending: Option<Pending>,
    dirty: bool,
    pub(crate) storage: StorageStats,
    /// Set while the multigraph layer edits the projected edges of a multigraph lineage, which
    /// the public edge methods refuse otherwise (see `multi`).
    pub(crate) unlocked: bool,
    /// The version a merge brings in, recorded by the next commit (`VersionMeta::merged`).
    pub(crate) merging: Option<Merging>,
    /// Inside a transaction, its claims on the IDs it interned.
    pub(crate) claims: Option<Claims>,
    /// Who holds the IDs that the workspace interns, if they are not the lineage's for good.
    pub(crate) tentative: Option<Arc<Tentative>>,
    mode: EditMode,
}

/// Only ordinary edits must finish on cancellation. A transaction rolls back, and a draft
/// is not visible to the caller.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EditMode {
    Ordinary,
    Draft,
    Transaction,
}

/// A running [`Graph::transaction`]: what it changed is taken back when this is dropped, however
/// that comes about, unless it was kept.
struct Transaction<'g> {
    graph: &'g mut Graph,
    /// What the workspace was before; nothing once the changes are kept.
    before: Option<Before>,
}

struct Before {
    state: GraphState,
    parent: Option<Arc<VersionMeta>>,
    pending: Option<Pending>,
    /// The claims of the transaction around this one, if this one has claims of its own.
    claims: Option<Option<Claims>>,
    dirty: bool,
    storage: StorageStats,
    unlocked: bool,
    mode: EditMode,
}

impl<'g> Transaction<'g> {
    fn begin(graph: &'g mut Graph, claims: bool) -> Transaction<'g> {
        let before = Before {
            state: graph.state.clone(),
            parent: graph.parent.clone(),
            pending: graph.pending.as_mut().map(std::mem::take),
            claims: claims.then(|| graph.claims.replace(Claims::default())),
            dirty: graph.dirty,
            storage: graph.storage,
            unlocked: graph.unlocked,
            mode: std::mem::replace(&mut graph.mode, EditMode::Transaction),
        };
        Transaction {
            graph,
            before: Some(before),
        }
    }

    /// Whether somebody sees the changes once they are kept.
    fn is_outermost(&self) -> bool {
        let before = self.before.as_ref();
        before.is_some_and(|before| before.mode == EditMode::Ordinary)
    }

    fn keep(mut self) {
        let Some(before) = self.before.take() else {
            return;
        };
        let g = &mut *self.graph;
        if let Some(outer) = before.claims {
            let claims = std::mem::replace(&mut g.claims, outer).unwrap_or_default();
            match &mut g.claims {
                Some(outer) => outer.absorb(claims),
                None => match &g.tentative {
                    Some(tentative) => tentative.absorb(claims),
                    None => g.lineage.symbols.keep(claims),
                },
            }
        }
        if let Some(mut outer) = before.pending {
            let inner = g.pending.take().expect("edits keep the pending set");
            outer.absorb(inner);
            g.pending = Some(outer);
        }
        g.unlocked = before.unlocked;
        g.mode = before.mode;
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        let Some(before) = self.before.take() else {
            return;
        };
        let g = &mut *self.graph;
        // What the transaction has made can be large, and is nobody else's.
        drop(Large::new((
            std::mem::replace(&mut g.state, before.state),
            std::mem::replace(&mut g.pending, before.pending),
        )));
        g.parent = before.parent;
        g.dirty = before.dirty;
        g.storage = before.storage;
        g.unlocked = before.unlocked;
        g.mode = before.mode;
        if let Some(outer) = before.claims {
            let claims = std::mem::replace(&mut g.claims, outer).unwrap_or_default();
            g.lineage.symbols.release(claims);
        }
    }
}

/// What the next commit records as the version it merged.
#[derive(Clone)]
pub(crate) struct Merging {
    pub(crate) version: Arc<VersionMeta>,
    /// See [`VersionMeta::explained`].
    pub(crate) explained: bool,
    pub(crate) own: Own,
}

impl Merging {
    /// For a merge of `version`, with what it has changed itself if it is explained.
    pub(crate) fn new(version: &Snapshot, own: Option<Own>) -> Merging {
        Merging {
            version: version.inner.meta.clone(),
            explained: own.is_some(),
            own: own.unwrap_or_default(),
        }
    }

    pub(crate) fn unexplained(version: &Snapshot) -> Merging {
        Merging::new(version, None)
    }
}

impl fmt::Debug for Graph {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Graph")
            .field("directed", &self.lineage.directed)
            .field("multigraph", &self.lineage.multi)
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
        Graph::with_lineage(Lineage::new(directed))
    }

    pub(crate) fn with_lineage(lineage: Arc<Lineage>) -> Self {
        Graph {
            lineage,
            parent: None,
            state: GraphState::default(),
            pending: None,
            dirty: false,
            storage: StorageStats::default(),
            unlocked: false,
            merging: None,
            claims: None,
            tentative: None,
            mode: EditMode::Ordinary,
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

    /// `RequiresSimpleGraph` in a multigraph lineage, whose edges change through their parallel
    /// edges (see [`Graph::add_parallel_edge`]).
    #[inline]
    pub(crate) fn require_simple(&self) -> Result<()> {
        if self.lineage.multi && !self.unlocked {
            Err(Error::RequiresSimpleGraph)
        } else {
            Ok(())
        }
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

    /// The version this workspace was branched from or last committed, while it has no
    /// uncommitted edits (`None` if it has some, or no parent). `O(1)`.
    pub fn head(&self) -> Option<Snapshot> {
        if self.dirty {
            return None;
        }
        let meta = self.parent.as_ref()?.clone();
        Some(Snapshot {
            inner: Arc::new(SnapshotInner {
                lineage: self.lineage.clone(),
                tentative: self.tentative.clone(),
                meta,
                state: self.state.clone(),
                lookups: Mutex::new(self.state.lookups.clone()),
                lists_read: AtomicU64::new(0),
                digest: Once::default(),
                frozen: Once::default(),
                sparql: Once::default(),
            }),
        })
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
        self.state.find(&self.lineage.symbols, id)
    }

    pub(crate) fn names_view(&self) -> NamesView {
        self.lineage.symbols.view()
    }

    /// The working state with the indexes of `kinds`, which the workspace keeps up to date from
    /// now on.
    pub(crate) fn with_lookups(&mut self, kinds: &[Kind]) -> GraphState {
        if !self.state.lookups.has_all(kinds) {
            let parent = self.parent.as_ref().zip(self.pending.as_ref());
            // (During a transaction, the pending changes are not all since the parent.)
            let parent = parent.filter(|_| self.mode != EditMode::Transaction);
            let parent = parent.map(|(version, pending)| {
                let changes = move |edges: bool| -> lookup::Changes<'_> {
                    if edges {
                        let changes = pending.edge_attrs.iter();
                        Box::new(changes.map(|((edge, key), (before, _))| (*edge, key, before)))
                    } else {
                        let changes = pending.node_attrs.iter();
                        Box::new(
                            changes.map(|((node, key), (before, _))| ((*node, 0), key, before)),
                        )
                    }
                };
                (version, changes)
            });
            lookup::of_workspace(&mut self.state, kinds, parent, &self.lineage);
        }
        self.state.clone()
    }

    /// Runs `f`; if it fails or does not return (a panic, or [`crate::cancel`]), the working state,
    /// parent version, pending changes and counters are restored to what they were before (an
    /// all-or-nothing composite edit), and the IDs that `f` interned leave the lineage's symbol table
    /// unless another branch interned them too. The persistent graph state is shared, not copied,
    /// and `f` records its changes into a fresh pending set that is merged into the workspace's on
    /// success, so the cost is proportional to the keys `f` touches, not to the pending changes
    /// accumulated before.
    ///
    /// Snapshots that `f` commits must not leave a failing `f`: they may hold IDs that are taken
    /// back.
    pub(crate) fn transaction<T>(&mut self, f: impl FnOnce(&mut Graph) -> Result<T>) -> Result<T> {
        self.attempt(true, f)
    }

    /// [`Graph::transaction`], with `claims`. Without them, the IDs that a failing `f` interned stay,
    /// which saves noting each of them, and the caller has to take them back.
    pub(crate) fn attempt<T>(
        &mut self,
        claims: bool,
        f: impl FnOnce(&mut Graph) -> Result<T>,
    ) -> Result<T> {
        self.look_before();
        let transaction = Transaction::begin(self, claims);
        let out = f(transaction.graph);
        if out.is_ok() {
            if transaction.is_outermost() {
                cancel::last_look();
            }
            transaction.keep();
        }
        out
    }

    /// Runs the edit `f`. Once it has begun it finishes, whatever is cancelled meanwhile, except in a
    /// transaction, which undoes it, and in a [`Graph::draft`].
    pub(crate) fn edit<T>(&mut self, f: impl FnOnce(&mut Graph) -> T) -> T {
        self.look_before();
        if self.mode != EditMode::Ordinary {
            f(self)
        } else {
            cancel::shield(|| f(self))
        }
    }

    /// Looks at the tokens before an edit or a commit, which finishes then: none begins after a
    /// cancellation. Whoever would undo it anyway only looks now and then.
    #[inline]
    fn look_before(&self) {
        if self.mode != EditMode::Ordinary {
            cancel::poll();
        } else {
            cancel::check();
        }
    }

    /// This workspace, for a computation that builds a new version in it. Only that version may leave
    /// the computation: a cancellation can stop the edits half way. (Hidden: for the importers of the
    /// Python binding.)
    #[doc(hidden)]
    pub fn draft(mut self) -> Graph {
        self.mode = EditMode::Draft;
        self
    }

    fn resolve(&self, id: &str) -> Result<Handle> {
        self.find(id).ok_or_else(|| Error::NodeNotFound(id.into()))
    }

    #[inline]
    pub(crate) fn key(&self, u: Handle, v: Handle) -> (Handle, Handle) {
        if self.lineage.directed {
            (u, v)
        } else {
            pair(u, v)
        }
    }

    /// Whether edits are recorded one by one, for a change set relative to the parent version.
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn note_node(&mut self, h: Handle, before: bool, after: bool) {
        self.dirty = true;
        if let Some(p) = &mut self.pending {
            p.node(h, before, after);
        }
    }

    pub(crate) fn note_edge(
        &mut self,
        key: (Handle, Handle),
        before: Option<u64>,
        after: Option<u64>,
    ) {
        self.dirty = true;
        if let Some(p) = &mut self.pending {
            p.edge(key, before, after);
        }
    }

    pub(crate) fn note_node_attr(
        &mut self,
        h: Handle,
        key: Arc<str>,
        before: Option<Value>,
        after: Option<Value>,
    ) {
        self.dirty = true;
        if let Some(p) = &mut self.pending {
            p.node_attr((h, key), before, after);
        }
    }

    pub(crate) fn note_edge_attr(
        &mut self,
        edge: (Handle, Handle),
        key: Arc<str>,
        before: Option<Value>,
        after: Option<Value>,
    ) {
        self.dirty = true;
        if let Some(p) = &mut self.pending {
            p.edge_attr((edge, key), before, after);
        }
    }

    /// Stores the attributes of node `h` (an empty map or `None` removes the entry).
    fn write_node_attrs(&mut self, h: Handle, attrs: Option<Arc<Attrs>>) {
        let mut copies = CopyStats::default();
        let attrs = attrs.filter(|a| !a.is_empty());
        if !self.state.lookups.is_empty() {
            let names = self.lineage.symbols.view();
            let old = self.state.node_attr_map(h).cloned();
            let order = |a: Handle, b: Handle| names.get(a).cmp(names.get(b));
            let lookups = &mut self.state.lookups;
            lookups.change(h, old.as_deref(), attrs.as_deref(), &order);
        }
        self.state.node_attrs.set(h as usize, attrs, &mut copies);
        self.storage.trie_nodes_copied += copies.copied;
        self.storage.trie_nodes_created += copies.created;
    }

    /// Stores the attributes of edges whose canonical keys start with `owner`: `changes` holds
    /// `(second handle, attributes)` sorted by handle, an empty map or `None` removing the
    /// entry. The owner's attribute bucket is rebuilt at most once, in `O(entries of the owner +
    /// changes)`, and every untouched map stays shared.
    pub(crate) fn write_edge_attrs_of(
        &mut self,
        owner: Handle,
        changes: &[(Handle, Option<Arc<Attrs>>)],
    ) {
        debug_assert!(changes.windows(2).all(|w| w[0].0 < w[1].0));
        if self.state.lookups.of_edges() {
            let names = self.lineage.symbols.view();
            let order = |a: Handle, b: Handle| names.get(a).cmp(names.get(b));
            for (second, attrs) in changes {
                let edge = (owner, *second);
                let old = self.state.edge_attr_map(edge).cloned();
                let lookups = &mut self.state.lookups;
                lookups.change_edge(edge, old.as_deref(), attrs.as_deref(), &order);
            }
        }
        let mut rest: &[(Handle, Arc<Attrs>)] = self
            .state
            .edge_attrs
            .get(owner as usize)
            .and_then(Option::as_ref)
            .map_or(&[], |b| b);
        let mut merged: Vec<(Handle, Arc<Attrs>)> = Vec::with_capacity(rest.len() + changes.len());
        let mut changed = false;
        for (second, attrs) in changes {
            let before = rest.partition_point(|e| e.0 < *second);
            merged.extend_from_slice(&rest[..before]);
            rest = &rest[before..];
            let present = rest.first().is_some_and(|e| e.0 == *second);
            if present {
                rest = &rest[1..];
            }
            match attrs.as_ref().filter(|a| !a.is_empty()) {
                Some(a) => {
                    merged.push((*second, a.clone()));
                    changed = true;
                }
                None => changed |= present,
            }
        }
        if !changed {
            return;
        }
        merged.extend_from_slice(rest);
        #[cfg(test)]
        work::add(&work::EDGE_ATTR_ENTRIES_WRITTEN, merged.len());
        let bucket = (!merged.is_empty()).then(|| EdgeAttrBucket::from(merged));
        let mut copies = CopyStats::default();
        self.state
            .edge_attrs
            .set(owner as usize, bucket, &mut copies);
        self.storage.trie_nodes_copied += copies.copied;
        self.storage.trie_nodes_created += copies.created;
    }

    /// Removes every attribute of node `h`, recording each removal.
    fn drop_node_attrs(&mut self, h: Handle) {
        if let Some(map) = self.state.node_attr_map(h).cloned() {
            for (k, v) in map.iter() {
                self.note_node_attr(h, k.clone(), Some(v.clone()), None);
            }
            self.write_node_attrs(h, None);
        }
    }

    /// Removes every attribute of the edges with the (distinct) canonical keys `edges`,
    /// recording each removal. Each owner's attribute bucket is rebuilt once.
    fn drop_edge_attrs(&mut self, edges: impl IntoIterator<Item = (Handle, Handle)>) {
        if self.state.edge_attrs.len() == 0 {
            return;
        }
        let mut doomed: Vec<((Handle, Handle), Arc<Attrs>)> = edges
            .into_iter()
            .filter_map(|e| Some((e, self.state.edge_attr_map(e)?.clone())))
            .collect();
        doomed.sort_unstable_by_key(|d| d.0);
        for (edge, map) in &doomed {
            for (k, v) in map.iter() {
                self.note_edge_attr(*edge, k.clone(), Some(v.clone()), None);
            }
        }
        for group in doomed.chunk_by(|a, b| a.0.0 == b.0.0) {
            let removals: Vec<(Handle, Option<Arc<Attrs>>)> =
                group.iter().map(|(e, _)| (e.1, None)).collect();
            self.write_edge_attrs_of(group[0].0.0, &removals);
        }
    }

    /// Resolves an existing edge to its canonical key.
    fn resolve_edge(&self, u: &str, v: &str) -> Result<(Handle, Handle)> {
        let (hu, hv) = (self.resolve(u)?, self.resolve(v)?);
        if self
            .state
            .edge_weight(hu, hv, &self.lineage.symbols.view())
            .is_none()
        {
            return Err(Error::EdgeNotFound(u.into(), v.into()));
        }
        Ok(self.key(hu, hv))
    }

    fn update_entry(&mut self, h: Handle, f: impl FnOnce(&mut NodeEntry, &mut StorageStats)) {
        let mut copies = CopyStats::default();
        let storage = &mut self.storage;
        self.state.nodes.update(h as usize, &mut copies, |slot| {
            assert!(!slot.is_vacant(), "validated node {h} missing");
            f(slot, storage)
        });
        self.storage.trie_nodes_copied += copies.copied;
        self.storage.trie_nodes_created += copies.created;
    }

    fn put_node(&mut self, h: Handle) {
        let mut copies = CopyStats::default();
        self.state
            .nodes
            .set(h as usize, NodeEntry::empty(), &mut copies);
        self.state.bound = self.state.bound.max(h as usize + 1);
        self.storage.trie_nodes_copied += copies.copied;
        self.storage.trie_nodes_created += copies.created;
    }

    /// Applies `ops` (see [`Bucket::apply`]) to the `out` (or `inc`) bucket of `h` and counts
    /// what was rebuilt.
    fn change_bucket(
        &mut self,
        h: Handle,
        incoming: bool,
        ops: &[(Handle, BucketOp)],
        before: impl Fn(Handle, Handle) -> bool,
    ) {
        self.update_entry(h, |e, st| {
            let b = if incoming { &mut e.inc } else { &mut e.out };
            if let Some(written) = b.apply(ops, before) {
                st.buckets_rebuilt += 1;
                st.bucket_entries_written += written as u64;
            }
        });
    }

    /// Inserts `adj` into the `out` (or `inc`) bucket of `h`.
    fn bucket_insert(&mut self, h: Handle, adj: Adj, incoming: bool, names: &NamesView) {
        let op = (adj.node, BucketOp::Insert(adj.weight()));
        self.change_bucket(h, incoming, &[op], |x, y| names.get(x) < names.get(y));
    }

    fn bucket_remove(&mut self, h: Handle, target: Handle, incoming: bool, names: &NamesView) {
        let op = (target, BucketOp::Remove);
        self.change_bucket(h, incoming, &[op], |x, y| names.get(x) < names.get(y));
    }

    fn bucket_reweigh(
        &mut self,
        h: Handle,
        target: Handle,
        weight: u64,
        incoming: bool,
        names: &NamesView,
    ) {
        let op = (target, BucketOp::Reweigh(weight));
        self.change_bucket(h, incoming, &[op], |x, y| names.get(x) < names.get(y));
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

    /// Adds nodes atomically: either every node is added or none is. Empty IDs, existing nodes
    /// and repeats of an earlier ID of the batch are rejected before any change; the error
    /// reported is the first one in input order (`EmptyNodeId`, `NodeExists`, `DuplicateNode`).
    ///
    /// Like every batch method, it converts each ID with `AsRef::as_ref` exactly once, before
    /// the lineage's symbol table is locked, so a conversion may read snapshots of the lineage.
    pub fn add_nodes<I, S>(&mut self, ids: I) -> Result<()>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let owned: Vec<S> = collected(ids);
        // Every ID is converted once, before the symbol table is locked (a conversion may read
        // snapshots of this lineage), and that one result is validated and interned.
        let ticker = Ticker::new();
        let ids = owned.iter().inspect(|_| ticker.tick()).map(AsRef::as_ref);
        let ids: Vec<&str> = ids.collect();
        self.edit(|g| g.insert_nodes(&ids))
    }

    /// [`Graph::add_nodes`] for a workspace that nobody else sees, or in a transaction: polls for a
    /// cancellation, which leaves the workspace in any state.
    pub(crate) fn insert_nodes(&mut self, ids: &[&str]) -> Result<()> {
        let ticker = Ticker::new();
        if ids.is_empty() {
            return Ok(());
        }
        let known = self.lineage.symbols.lookup_many(ids);
        // One pass in input order, so the first invalid ID decides the error.
        let mut seen: HashSet<&str> = HashSet::with_capacity(ids.len());
        let mut fresh = 0usize;
        for (&id, h) in ids.iter().zip(&known) {
            ticker.tick();
            if id.is_empty() {
                return Err(Error::EmptyNodeId);
            }
            if h.is_some_and(|h| self.state.contains(h)) {
                return Err(Error::NodeExists(id.into()));
            }
            if !seen.insert(id) {
                return Err(Error::DuplicateNode(id.into()));
            }
            fresh += usize::from(h.is_none());
        }
        drop(seen);
        if !live_nodes_fit(self.state.nodes.len(), ids.len())
            || self.lineage.symbols.len().saturating_add(fresh) > MAX_HANDLES
        {
            return Err(Error::CapacityExceeded);
        }
        let symbols = &self.lineage.symbols;
        let handles = match (&mut self.claims, &self.tentative) {
            (None, Some(tentative)) => {
                tentative.intern(|claims| symbols.intern_many(ids, claims))?
            }
            (claims, _) => symbols.intern_many(ids, claims.as_mut())?,
        };
        // Slots a bottom-up build would cover: up to the largest new handle. Handles are
        // lineage-wide, so a few new nodes can have large handles (for example on a branch of an
        // empty root after siblings interned many IDs); those are inserted by path copying.
        let span = handles.iter().map(|&h| h as usize + 1).max().unwrap_or(0);
        if self.state.nodes.len() == 0 && handles.len().saturating_mul(DENSE_BUILD_FACTOR) >= span {
            // Bulk load into an empty version: build the trie bottom-up in one pass.
            let mut dense: Vec<NodeEntry> = vec![NodeEntry::vacant(); span];
            #[cfg(test)]
            work::add(&work::DENSE_NODE_SLOTS, span);
            for &h in &handles {
                dense[h as usize] = NodeEntry::empty();
            }
            self.state.nodes = PVec::from_dense(&dense);
            self.state.bound = self.state.bound.max(span);
            self.storage.trie_nodes_created += self.state.nodes.node_count();
            for &h in &handles {
                self.note_node(h, false, true);
            }
        } else {
            for h in handles {
                ticker.tick();
                self.put_node(h);
                self.note_node(h, false, true);
            }
        }
        Ok(())
    }

    /// Removes nodes and all their incident edges atomically: every ID must exist and appear
    /// once, otherwise nothing changes (first error in input order: `NodeNotFound`, then
    /// `DuplicateNode`). Whatever the batch removes at a remaining node is removed in one step.
    pub fn remove_nodes<I, S>(&mut self, ids: I) -> Result<()>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let owned: Vec<S> = collected(ids);
        let ids: Vec<&str> = owned.iter().map(AsRef::as_ref).collect();
        let known = self.lineage.symbols.lookup_many(&ids);
        let mut handles = Vec::with_capacity(ids.len());
        let mut first_error = None;
        for (&id, h) in ids.iter().zip(&known) {
            match h.filter(|&h| self.state.contains(h)) {
                Some(h) => handles.push(h),
                None => {
                    first_error = Some(Error::NodeNotFound(id.into()));
                    break;
                }
            }
        }
        if let Some(d) = first_duplicate(handles.iter().map(|&h| (h, 0))) {
            return Err(Error::DuplicateNode(ids[d].into()));
        }
        if let Some(e) = first_error {
            return Err(e);
        }
        self.edit(|g| g.drop_nodes(&handles));
        Ok(())
    }

    /// Removes the (distinct) nodes `nodes` with their incident edges and the attributes of
    /// both, recording everything. Each bucket of a remaining node is rebuilt once.
    fn drop_nodes(&mut self, nodes: &[Handle]) {
        let directed = self.lineage.directed;
        let gone: HashSet<Handle> = nodes.iter().copied().collect();
        let mut edges = Vec::new();
        let mut ops = Vec::new();
        for &h in nodes {
            let entry = self
                .state
                .entry(h)
                .cloned()
                .expect("validated node present");
            for a in entry.out.view() {
                let key = self.key(h, a.node);
                if !gone.contains(&a.node) {
                    ops.push((a.node, directed, h, BucketOp::Remove));
                } else if key.0 != h {
                    continue; // an undirected edge that the other end lists as its own
                }
                self.note_edge(key, Some(a.weight()), None);
                edges.push(key);
            }
            // Arcs from other removed nodes are in the lists of those.
            for a in entry.inc.view() {
                if !gone.contains(&a.node) {
                    ops.push((a.node, false, h, BucketOp::Remove));
                    self.note_edge((a.node, h), Some(a.weight()), None);
                    edges.push((a.node, h));
                }
            }
        }
        let names = self.lineage.symbols.view();
        self.state.edge_count -= edges.len();
        self.apply_bucket_ops(ops, &names);
        self.drop_edge_attrs(edges);
        for &h in nodes {
            self.drop_node_attrs(h);
            let mut copies = CopyStats::default();
            self.state
                .nodes
                .set(h as usize, NodeEntry::vacant(), &mut copies);
            self.storage.trie_nodes_copied += copies.copied;
            self.note_node(h, true, false);
        }
    }

    /// Removes edges atomically: every edge must exist and appear once (for undirected graphs
    /// in either orientation), otherwise nothing changes (first error in input order:
    /// `NodeNotFound`, `EdgeNotFound`, then `DuplicateEdge`).
    pub fn remove_edges<I, S>(&mut self, edges: I) -> Result<()>
    where
        I: IntoIterator<Item = (S, S)>,
        S: AsRef<str>,
    {
        self.require_simple()?;
        let owned: Vec<(S, S)> = collected(edges);
        let edges: Vec<(&str, &str)> = owned
            .iter()
            .map(|(u, v)| (u.as_ref(), v.as_ref()))
            .collect();
        let resolved = self.resolve_existing_edges(&edges)?;
        self.edit(|g| {
            let mut keys = Vec::with_capacity(resolved.len());
            let mut ops = Vec::with_capacity(2 * resolved.len());
            for (hu, hv, w) in resolved {
                let key = g.key(hu, hv);
                push_edge_ops(&mut ops, g.lineage.directed, key, BucketOp::Remove);
                g.note_edge(key, Some(w), None);
                keys.push(key);
            }
            g.state.edge_count -= keys.len();
            g.apply_bucket_ops(ops, &g.names_view());
            g.drop_edge_attrs(keys);
        });
        Ok(())
    }

    /// Changes the weights of existing edges atomically: every edge must exist and appear once,
    /// otherwise nothing changes (same error rules as [`Graph::remove_edges`]).
    pub fn set_weights<I, S>(&mut self, edges: I) -> Result<()>
    where
        I: IntoIterator<Item = (S, S, u64)>,
        S: AsRef<str>,
    {
        self.require_simple()?;
        let owned: Vec<(S, S, u64)> = collected(edges);
        let edges: Vec<(&str, &str)> = owned
            .iter()
            .map(|(u, v, _)| (u.as_ref(), v.as_ref()))
            .collect();
        let mut changes = self.resolve_existing_edges(&edges)?;
        self.edit(|g| {
            let mut weights = owned.iter().map(|&(_, _, weight)| weight);
            // The same weight is a net-zero edit that keeps the stored blocks shared.
            changes.retain_mut(|change| {
                let weight = weights.next().expect("one weight for each edge");
                let old = std::mem::replace(&mut change.2, weight);
                g.note_edge(g.key(change.0, change.1), Some(old), Some(weight));
                old != weight
            });
            g.reweigh_all(&changes);
        });
        Ok(())
    }

    /// Rewrites the weights of distinct existing edges `(u, v, weight)`, each bucket once.
    pub(crate) fn reweigh_all(&mut self, edges: &[(Handle, Handle, u64)]) {
        let mut ops = Vec::with_capacity(2 * edges.len());
        for &(u, v, weight) in edges {
            let op = BucketOp::Reweigh(weight);
            push_edge_ops(&mut ops, self.lineage.directed, (u, v), op);
            self.state.weight_bound = self.state.weight_bound.max(weight);
        }
        self.apply_bucket_ops(ops, &self.names_view());
    }

    /// Resolves a batch of existing edges to `(u, v, current weight)`, reporting the first
    /// error in input order (unknown endpoint, missing edge, then a duplicate of an earlier
    /// edge).
    fn resolve_existing_edges(&self, edges: &[(&str, &str)]) -> Result<Vec<(Handle, Handle, u64)>> {
        let names = self.lineage.symbols.view();
        let ends: Vec<&str> = edges.iter().flat_map(|&(u, v)| [u, v]).collect();
        self.resolve_edges(&ends, |i, hu, hv| {
            let (u, v) = edges[i];
            self.state
                .edge_weight(hu, hv, &names)
                .ok_or_else(|| Error::EdgeNotFound(u.into(), v.into()))
        })
    }

    /// Resolves the end nodes of a batch of edges: `ends` holds both of the first edge, then both
    /// of the second one, and so on. `weigh` gets the position of an edge and its ends, and says
    /// its weight or what is wrong with it. The first error in input order is reported: an unknown
    /// endpoint, that of `weigh`, then a duplicate of an earlier edge.
    fn resolve_edges(
        &self,
        ends: &[&str],
        weigh: impl Fn(usize, Handle, Handle) -> Result<u64>,
    ) -> Result<Vec<(Handle, Handle, u64)>> {
        let ticker = Ticker::new();
        let known = self.lineage.symbols.lookup_many(ends);
        let present = |i: usize| {
            known[i]
                .filter(|&h| self.state.contains(h))
                .ok_or_else(|| Error::NodeNotFound(ends[i].into()))
        };
        let count = ends.len() / 2;
        let mut resolved = Vec::with_capacity(count);
        let checked = (0..count).try_for_each(|i| {
            ticker.tick();
            let (hu, hv) = (present(2 * i)?, present(2 * i + 1)?);
            resolved.push((hu, hv, weigh(i, hu, hv)?));
            Ok(())
        });
        // A duplicate among the edges before the first other error comes earlier in input order.
        if let Some(d) = first_duplicate(resolved.iter().map(|&(u, v, _)| self.key(u, v))) {
            return Err(Error::DuplicateEdge(
                ends[2 * d].into(),
                ends[2 * d + 1].into(),
            ));
        }
        checked.map(|()| resolved)
    }

    /// Removes a node, all incident edges and their attributes. Re-adding the same ID later
    /// yields an isolated node without attributes; removed edges are never resurrected.
    pub fn remove_node(&mut self, id: &str) -> Result<()> {
        let h = self.resolve(id)?;
        self.edit(|g| g.drop_nodes(&[h]));
        Ok(())
    }

    /// Adds an edge. Errors: missing endpoint (`NodeNotFound`), existing edge (`EdgeExists`).
    pub fn add_edge(&mut self, u: &str, v: &str, weight: u64) -> Result<()> {
        self.look_before();
        self.require_simple()?;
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
    /// batch (either orientation for undirected graphs) are rejected before any change. The first
    /// missing endpoint, existing edge or repeated pair in input order wins. Buckets touched
    /// by the batch are rebuilt once per node.
    pub fn add_edges<I, S>(&mut self, edges: I) -> Result<()>
    where
        I: IntoIterator<Item = (S, S, u64)>,
        S: AsRef<str>,
    {
        self.require_simple()?;
        let owned: Vec<(S, S, u64)> = collected(edges);
        let ticker = Ticker::new();
        // Endpoints are converted once, before the symbol table is locked.
        let edges: Vec<(&str, &str, u64)> = owned
            .iter()
            .inspect(|_| ticker.tick())
            .map(|(u, v, w)| (u.as_ref(), v.as_ref(), *w))
            .collect();
        self.edit(|g| g.insert_named_edges(&edges))
    }

    /// [`Graph::add_edges`] under the conditions of [`Graph::insert_nodes`].
    pub(crate) fn insert_named_edges(&mut self, edges: &[(&str, &str, u64)]) -> Result<()> {
        if edges.is_empty() {
            return Ok(());
        }
        let names = self.lineage.symbols.view();
        // Without any edge in the version, no edge can already exist.
        let check_existing = self.state.edge_count > 0;
        let ends: Vec<&str> = edges.iter().flat_map(|&(u, v, _)| [u, v]).collect();
        let resolved = self.resolve_edges(&ends, |i, hu, hv| {
            let (u, v, weight) = edges[i];
            if check_existing && self.state.edge_weight(hu, hv, &names).is_some() {
                return Err(Error::EdgeExists(u.into(), v.into()));
            }
            Ok(weight)
        })?;
        self.insert_edges(&resolved, &names);
        Ok(())
    }

    /// Inserts validated edges `(u, v, weight)` (new and distinct, between present nodes) and
    /// records them; every touched bucket is rebuilt once.
    pub(crate) fn insert_edges(&mut self, edges: &[(Handle, Handle, u64)], names: &NamesView) {
        let ticker = Ticker::new();
        if edges.is_empty() {
            return;
        }
        let order = self.neighbor_order(edges.len());
        let plan = self.plan_links(edges, &order, names);
        self.apply_links(&plan, &order, names);
        self.state.edge_count += edges.len();
        for &(hu, hv, w) in edges {
            ticker.tick();
            self.state.weight_bound = self.state.weight_bound.max(w);
            let key = self.key(hu, hv);
            self.note_edge(key, None, Some(w));
        }
    }

    /// How a batch of `k` edges orders neighbors: the lineage's ID-rank table when it already
    /// covers this version or the batch is large enough to amortize extending it to the version's
    /// handles (cached), otherwise direct ID comparison.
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
        let ticker = Ticker::new();
        let directed = self.lineage.directed;
        let mut entries: Vec<(Handle, bool, Adj)> = Vec::with_capacity(edges.len() * 2);
        for &(u, v, w) in edges {
            ticker.tick();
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
                    ticker.tick();
                    let s = slot(e.0, e.1);
                    sorted[next[s]] = e;
                    next[s] += 1;
                }
                for s in 0..starts.len() - 1 {
                    ticker.tick();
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
        let ticker = Ticker::new();
        let before = |x: Handle, y: Handle| match order {
            NeighborOrder::Ranks(ranks) => ranks[x as usize] < ranks[y as usize],
            NeighborOrder::Names => names.get(x) < names.get(y),
        };
        let mut ops = Vec::new();
        for group in plan.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            ticker.tick();
            let incoming = group[0].1;
            self.update_entry(group[0].0, |e, st| {
                let b = if incoming { &mut e.inc } else { &mut e.out };
                let written = if b.is_empty() {
                    // Every bucket of a bulk load: built directly.
                    *b = Bucket::from_sorted_iter(group.iter().map(|f| f.2));
                    Some(group.len())
                } else {
                    ops.clear();
                    ops.extend(
                        group
                            .iter()
                            .map(|f| (f.2.node, BucketOp::Insert(f.2.weight()))),
                    );
                    b.apply(&ops, before)
                };
                if let Some(written) = written {
                    st.buckets_rebuilt += 1;
                    st.bucket_entries_written += written as u64;
                }
            });
        }
    }

    /// Removes an existing edge and its attributes.
    pub fn remove_edge(&mut self, u: &str, v: &str) -> Result<()> {
        self.look_before();
        self.require_simple()?;
        let (hu, hv) = (self.resolve(u)?, self.resolve(v)?);
        let names = self.lineage.symbols.view();
        let w = self
            .state
            .edge_weight(hu, hv, &names)
            .ok_or_else(|| Error::EdgeNotFound(u.into(), v.into()))?;
        self.unlink(hu, hv, &names);
        self.state.edge_count -= 1;
        let key = self.key(hu, hv);
        self.drop_edge_attrs([key]);
        self.note_edge(key, Some(w), None);
        Ok(())
    }

    /// Changes the weight of an existing edge (one logical change, even if repeated).
    pub fn set_weight(&mut self, u: &str, v: &str, weight: u64) -> Result<()> {
        self.look_before();
        self.require_simple()?;
        let (hu, hv) = (self.resolve(u)?, self.resolve(v)?);
        let names = self.lineage.symbols.view();
        let old = self
            .state
            .edge_weight(hu, hv, &names)
            .ok_or_else(|| Error::EdgeNotFound(u.into(), v.into()))?;
        if weight != old {
            self.reweigh(hu, hv, weight, &names);
        }
        let key = self.key(hu, hv);
        self.note_edge(key, Some(old), Some(weight));
        Ok(())
    }

    /// Rewrites the weight of an existing edge in both adjacency directions.
    pub(crate) fn reweigh(&mut self, hu: Handle, hv: Handle, weight: u64, names: &NamesView) {
        self.bucket_reweigh(hu, hv, weight, false, names);
        if self.lineage.directed {
            self.bucket_reweigh(hv, hu, weight, true, names);
        } else if hu != hv {
            self.bucket_reweigh(hv, hu, weight, false, names);
        }
        self.state.weight_bound = self.state.weight_bound.max(weight);
    }

    /// Adds an isolated node with attributes, atomically (the rules of [`Graph::add_node`] and
    /// [`Graph::set_node_attrs`]). The ID and the attributes are validated before the ID is
    /// interned, so a rejected node takes up no handle in the lineage.
    pub fn add_node_with_attrs<I, K>(&mut self, id: &str, attrs: I) -> Result<()>
    where
        I: IntoIterator<Item = (K, Value)>,
        K: AsRef<str>,
    {
        let owned: Vec<(K, Value)> = attrs.into_iter().collect();
        let attrs: Vec<(&str, &Value)> = owned.iter().map(|(k, v)| (k.as_ref(), v)).collect();
        if id.is_empty() {
            return Err(Error::EmptyNodeId);
        }
        if self.has_node(id) {
            return Err(Error::NodeExists(id.into()));
        }
        let mut seen: HashSet<&str> = HashSet::with_capacity(attrs.len());
        for &(key, value) in &attrs {
            check_value(value)?;
            if !seen.insert(key) {
                return Err(Error::DuplicateAttribute {
                    target: node_target(id),
                    key: key.into(),
                });
            }
        }
        self.transaction(|g| {
            g.add_node(id)?;
            g.set_node_attrs(attrs.iter().map(|&(k, v)| (id, k, v.clone())))
        })
    }

    /// Adds an edge with attributes, atomically (the rules of [`Graph::add_edge`] and
    /// [`Graph::set_edge_attrs`]).
    pub fn add_edge_with_attrs<I, K>(
        &mut self,
        u: &str,
        v: &str,
        weight: u64,
        attrs: I,
    ) -> Result<()>
    where
        I: IntoIterator<Item = (K, Value)>,
        K: AsRef<str>,
    {
        let attrs: Vec<(K, Value)> = attrs.into_iter().collect();
        self.transaction(|g| {
            g.add_edge(u, v, weight)?;
            g.set_edge_attrs(attrs.iter().map(|(k, x)| (u, v, k.as_ref(), x.clone())))
        })
    }

    /// Sets attribute `key` of node `id` to `value`, adding or replacing it (see
    /// [`Graph::set_node_attrs`]).
    ///
    /// ```
    /// use chronograph_core::{Graph, Value};
    ///
    /// let mut g = Graph::undirected();
    /// g.add_node("a")?;
    /// g.set_node_attr("a", "population", 120_000)?;
    /// g.set_node_attr("a", "tags", vec![Value::from("port"), Value::from("hub")])?;
    /// let v1 = g.commit("v1");
    /// assert_eq!(v1.node_attr("a", "population")?, Some(Value::Int(120_000)));
    /// g.remove_node_attr("a", "tags")?;
    /// assert_eq!(g.node_attrs("a")?.len(), 1);
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn set_node_attr(&mut self, id: &str, key: &str, value: impl Into<Value>) -> Result<()> {
        self.set_node_attrs([(id, key, value.into())])
    }

    /// Sets node attributes atomically from `(node, key, value)` triples: every node must exist,
    /// every `(node, key)` pair may appear once (`DuplicateAttribute`), and no value may be
    /// [`Value::Null`] or nest deeper than [`crate::MAX_VALUE_DEPTH`] (`InvalidArgument`);
    /// otherwise nothing changes. The first error in input order is reported. Setting an
    /// attribute to its current value is a net-zero edit that keeps the stored map shared.
    pub fn set_node_attrs<I, S, K>(&mut self, items: I) -> Result<()>
    where
        I: IntoIterator<Item = (S, K, Value)>,
        S: AsRef<str>,
        K: AsRef<str>,
    {
        let items: Vec<(S, K, Value)> = collected(items);
        self.edit(|g| g.put_node_attrs(&items))
    }

    fn put_node_attrs<S, K>(&mut self, items: &[(S, K, Value)]) -> Result<()>
    where
        S: AsRef<str>,
        K: AsRef<str>,
    {
        let ticker = Ticker::new();
        let mut plan = AttrPlan::new(items.len());
        let mut ids: Vec<&str> = Vec::with_capacity(items.len());
        let checked = items.iter().try_for_each(|(id, key, value)| {
            ticker.tick();
            let id = id.as_ref();
            let h = self.resolve(id)?;
            check_value(value)?;
            plan.push((h, 0), key.as_ref());
            ids.push(id);
            Ok(())
        });
        // A repetition among the items before the first other error comes earlier in the input.
        if let Some(i) = plan.sort() {
            return Err(Error::DuplicateAttribute {
                target: node_target(ids[i]),
                key: plan.name(i).to_string(),
            });
        }
        checked?;
        for group in plan.order.chunk_by(|a, b| a.0 == b.0) {
            ticker.tick();
            let h = (group[0].0 >> 32) as Handle;
            let sets = group.iter().map(|&(_, i)| (plan.name(i), &items[i].2));
            let current = self.state.node_attr_map(h).cloned();
            let note = |key, before, after| self.note_node_attr(h, key, before, after);
            if let Some(map) = assigned(current.as_deref(), sets, note) {
                self.write_node_attrs(h, Some(Arc::new(map)));
            }
        }
        Ok(())
    }

    /// Removes attribute `key` of node `id` (`AttributeNotFound` if it is not set).
    pub fn remove_node_attr(&mut self, id: &str, key: &str) -> Result<()> {
        self.remove_node_attrs([(id, key)])
    }

    /// Removes node attributes atomically from `(node, key)` pairs: every attribute must be set
    /// and appear once; otherwise nothing changes (first error in input order).
    pub fn remove_node_attrs<I, S, K>(&mut self, items: I) -> Result<()>
    where
        I: IntoIterator<Item = (S, K)>,
        S: AsRef<str>,
        K: AsRef<str>,
    {
        let items: Vec<(S, K)> = collected(items);
        self.edit(|g| g.drop_attrs_of_nodes(&items))
    }

    fn drop_attrs_of_nodes<S, K>(&mut self, items: &[(S, K)]) -> Result<()>
    where
        S: AsRef<str>,
        K: AsRef<str>,
    {
        let ticker = Ticker::new();
        let mut plan: BTreeMap<Handle, Vec<Arc<str>>> = BTreeMap::new();
        let mut seen: HashSet<(Handle, &str)> = HashSet::with_capacity(items.len());
        for (id, key) in items {
            ticker.tick();
            let (id, key) = (id.as_ref(), key.as_ref());
            let h = self.resolve(id)?;
            let attrs = self.state.node_attr_map(h);
            check_removal(attrs, key, seen.insert((h, key)), || node_target(id))?;
            plan.entry(h).or_default().push(key.into());
        }
        drop(seen);
        for (h, keys) in plan {
            ticker.tick();
            let mut map = self
                .state
                .node_attr_map(h)
                .map_or_else(Attrs::new, |m| (**m).clone());
            for key in keys {
                let before = map.remove(&key);
                self.note_node_attr(h, key, before, None);
            }
            self.write_node_attrs(h, Some(Arc::new(map)));
        }
        Ok(())
    }

    /// Sets attribute `key` of edge `(u, v)` to `value` (see [`Graph::set_edge_attrs`]).
    pub fn set_edge_attr(
        &mut self,
        u: &str,
        v: &str,
        key: &str,
        value: impl Into<Value>,
    ) -> Result<()> {
        self.set_edge_attrs([(u, v, key, value.into())])
    }

    /// Sets edge attributes atomically from `(u, v, key, value)` tuples, with the rules of
    /// [`Graph::set_node_attrs`]: every edge must exist (either orientation if undirected; the
    /// two orientations name the same edge) and every `(edge, key)` pair may appear once.
    pub fn set_edge_attrs<I, S, K>(&mut self, items: I) -> Result<()>
    where
        I: IntoIterator<Item = (S, S, K, Value)>,
        S: AsRef<str>,
        K: AsRef<str>,
    {
        self.require_simple()?;
        let items: Vec<(S, S, K, Value)> = collected(items);
        self.edit(|g| g.put_edge_attrs(&items))
    }

    fn put_edge_attrs<S, K>(&mut self, items: &[(S, S, K, Value)]) -> Result<()>
    where
        S: AsRef<str>,
        K: AsRef<str>,
    {
        let ticker = Ticker::new();
        let mut plan = AttrPlan::new(items.len());
        let mut given: Vec<(&str, &str)> = Vec::with_capacity(items.len());
        let mut last = None;
        let checked = items.iter().try_for_each(|(u, v, key, value)| {
            ticker.tick();
            let ends = (u.as_ref(), v.as_ref());
            // The attributes of one edge usually follow each other.
            let edge = match last {
                Some((before, edge)) if before == ends => edge,
                _ => self.resolve_edge(ends.0, ends.1)?,
            };
            last = Some((ends, edge));
            check_value(value)?;
            plan.push(edge, key.as_ref());
            given.push(ends);
            Ok(())
        });
        // A repetition among the items before the first other error comes earlier in the input.
        if let Some(i) = plan.sort() {
            let (u, v) = given[i];
            return Err(Error::DuplicateAttribute {
                target: edge_target(u, v),
                key: plan.name(i).to_string(),
            });
        }
        checked?;
        // The plan is ordered by canonical key, so the edges of one owner are adjacent: each
        // owner's attribute bucket is rebuilt once for the whole batch.
        for owned in plan.order.chunk_by(|a, b| a.0 >> 32 == b.0 >> 32) {
            let owner = (owned[0].0 >> 32) as Handle;
            let mut maps = Vec::new();
            for group in owned.chunk_by(|a, b| a.0 == b.0) {
                ticker.tick();
                let edge = (owner, group[0].0 as Handle);
                let sets = group.iter().map(|&(_, i)| (plan.name(i), &items[i].3));
                let current = self.state.edge_attr_map(edge).cloned();
                let note = |key, before, after| self.note_edge_attr(edge, key, before, after);
                let Some(map) = assigned(current.as_deref(), sets, note) else {
                    continue;
                };
                #[cfg(test)]
                work::add(&work::EDGE_ATTRS_WRITTEN, map.len());
                maps.push((edge.1, Some(Arc::new(map))));
            }
            self.write_edge_attrs_of(owner, &maps);
        }
        Ok(())
    }

    /// Removes attribute `key` of edge `(u, v)` (`AttributeNotFound` if it is not set).
    pub fn remove_edge_attr(&mut self, u: &str, v: &str, key: &str) -> Result<()> {
        self.remove_edge_attrs([(u, v, key)])
    }

    /// Removes edge attributes atomically from `(u, v, key)` triples (rules of
    /// [`Graph::remove_node_attrs`]).
    pub fn remove_edge_attrs<I, S, K>(&mut self, items: I) -> Result<()>
    where
        I: IntoIterator<Item = (S, S, K)>,
        S: AsRef<str>,
        K: AsRef<str>,
    {
        self.require_simple()?;
        let items: Vec<(S, S, K)> = collected(items);
        self.edit(|g| g.drop_attrs_of_edges(&items))
    }

    fn drop_attrs_of_edges<S, K>(&mut self, items: &[(S, S, K)]) -> Result<()>
    where
        S: AsRef<str>,
        K: AsRef<str>,
    {
        let ticker = Ticker::new();
        let mut plan: BTreeMap<(Handle, Handle), Vec<Arc<str>>> = BTreeMap::new();
        let mut seen: HashSet<((Handle, Handle), &str)> = HashSet::with_capacity(items.len());
        for (u, v, key) in items {
            ticker.tick();
            let (u, v, key) = (u.as_ref(), v.as_ref(), key.as_ref());
            let edge = self.resolve_edge(u, v)?;
            let attrs = self.state.edge_attr_map(edge);
            check_removal(attrs, key, seen.insert((edge, key)), || edge_target(u, v))?;
            plan.entry(edge).or_default().push(key.into());
        }
        drop(seen);
        let plan: Vec<_> = plan.into_iter().collect();
        for group in plan.chunk_by(|a, b| a.0.0 == b.0.0) {
            let mut maps = Vec::with_capacity(group.len());
            for (edge, keys) in group {
                ticker.tick();
                let mut map = self
                    .state
                    .edge_attr_map(*edge)
                    .map_or_else(Attrs::new, |m| (**m).clone());
                for key in keys {
                    let before = map.remove(key);
                    self.note_edge_attr(*edge, key.clone(), before, None);
                }
                maps.push((edge.1, Some(Arc::new(map))));
            }
            self.write_edge_attrs_of(group[0].0.0, &maps);
        }
        Ok(())
    }

    /// Attributes of node `id` in the working state (an empty map if it has none).
    pub fn node_attrs(&self, id: &str) -> Result<Arc<Attrs>> {
        let h = self.resolve(id)?;
        Ok(self
            .state
            .node_attr_map(h)
            .cloned()
            .unwrap_or_else(empty_attrs))
    }

    /// Attributes of edge `(u, v)` in the working state (an empty map if it has none).
    pub fn edge_attrs(&self, u: &str, v: &str) -> Result<Arc<Attrs>> {
        let edge = self.resolve_edge(u, v)?;
        Ok(self
            .state
            .edge_attr_map(edge)
            .cloned()
            .unwrap_or_else(empty_attrs))
    }

    /// What a commit would record now as the changes since the parent.
    pub(crate) fn delta(&self) -> CommitDelta {
        let pending = self.pending.clone();
        pending.map(Pending::into_delta).unwrap_or_default()
    }

    /// Freezes the working state into a new immutable version and makes it this workspace's
    /// parent. Every commit, including an empty one, receives a new version ID. The state is
    /// shared, not copied (`O(1)`); normalizing the `p` keys touched since the last commit into
    /// the version's sorted delta costs `O(p log p)`.
    pub fn commit(&mut self, message: &str) -> Snapshot {
        self.seal(message, None, None)
    }

    /// Like [`Graph::commit`], with a caller-supplied timestamp (any `i64` scale, for example
    /// Unix milliseconds; Chronograph never reads a clock). Timestamps must not decrease along
    /// history: [`Error::TimeOrder`] if `timestamp` is earlier than the parent's time (its own
    /// timestamp or that of its nearest timestamped ancestor), and then nothing changes. See
    /// [`Snapshot::as_of`].
    pub fn commit_at(&mut self, message: &str, timestamp: i64) -> Result<Snapshot> {
        self.commit_again(message, Some(timestamp), None)
    }

    /// [`Graph::commit`] or [`Graph::commit_at`] for a commit that a repository holds. If other
    /// versions of its history had been loaded before, `after` is the [`VersionMeta::order`] of the
    /// last one that was made since.
    pub(crate) fn commit_again(
        &mut self,
        message: &str,
        timestamp: Option<i64>,
        after: Option<u64>,
    ) -> Result<Snapshot> {
        if let Some(previous) = self.parent.as_ref().and_then(|p| p.time())
            && let Some(timestamp) = timestamp
            && timestamp < previous
        {
            return Err(Error::TimeOrder {
                version: None,
                timestamp,
                parent: previous,
            });
        }
        Ok(self.seal(message, timestamp, after))
    }

    /// The timestamp of a commit made now that asks for `timestamp`.
    pub(crate) fn time_for(&self, timestamp: Option<i64>, times: Times) -> Option<i64> {
        let parent = self.parent.as_ref().and_then(|p| p.time());
        match times {
            Times::Keep => timestamp,
            Times::Move => timestamp.map(|own| parent.map_or(own, |parent| own.max(parent))),
        }
    }

    /// [`Graph::commit`], or [`Graph::commit_at`], if `then` succeeds with the version. If it fails or
    /// does not return, the workspace is as it was before. (Hidden: for the transactions of the Python
    /// binding, which publish the version.)
    #[doc(hidden)]
    pub fn commit_if<T, E: From<Error>>(
        &mut self,
        message: &str,
        timestamp: Option<i64>,
        times: Times,
        then: impl FnOnce(&Snapshot) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let mut committed = Graph {
            lineage: self.lineage.clone(),
            parent: self.parent.clone(),
            state: self.state.clone(),
            pending: self.pending.clone(),
            dirty: self.dirty,
            storage: self.storage,
            unlocked: self.unlocked,
            merging: self.merging.clone(),
            claims: None,
            tentative: self.tentative.clone(),
            mode: self.mode,
        };
        let timestamp = committed.time_for(timestamp, times);
        let version = committed.commit_again(message, timestamp, None)?;
        let out = then(&version)?;
        *self = committed;
        Ok(out)
    }

    fn seal(&mut self, message: &str, timestamp: Option<i64>, after: Option<u64>) -> Snapshot {
        self.look_before();
        let delta = self.pending.take().map(Pending::into_delta);
        debug_assert!(
            self.is_projection(delta.as_ref()),
            "an edge of a multigraph does not have the smallest weight of its parallel edges"
        );
        let mut delta = delta.unwrap_or_default();
        let parent = self.parent.take();
        let depth = parent.as_ref().map_or(0, |p| p.depth + 1);
        let time = timestamp.or_else(|| parent.as_ref().and_then(|p| p.time()));
        let (merged, explained) = match self.merging.take() {
            Some(merging) => {
                delta = delta.with_own(merging.own);
                (Some(merging.version), merging.explained)
            }
            None => (None, false),
        };
        let links = [&parent, &merged].into_iter().flatten();
        let first = links.map(|v| v.order + 1).max().unwrap_or(0);
        let order = match after {
            _ if merged.is_some() => first,
            Some(after) => first.max(after + 1),
            None => first.max(self.lineage.next_order()),
        };
        let meta = Arc::new(VersionMeta {
            lineage_id: self.lineage.id,
            seq: self.lineage.next_seq(),
            order,
            depth,
            parent,
            merged,
            explained,
            continues: None,
            message: message.into(),
            delta,
            time: time.unwrap_or(0),
            timed: time.is_some(),
            stamped: timestamp.is_some(),
            bound: self.state.bound,
            weight_bound: self.state.weight_bound,
            commit_id: OnceLock::new(),
            tentative: self.tentative.clone(),
        });
        self.parent = Some(meta.clone());
        self.pending = Some(Pending::default());
        self.dirty = false;
        Snapshot {
            inner: Arc::new(SnapshotInner {
                lineage: self.lineage.clone(),
                tentative: self.tentative.clone(),
                meta,
                state: self.state.clone(),
                lookups: Mutex::new(self.state.lookups.clone()),
                lists_read: AtomicU64::new(0),
                digest: Once::default(),
                frozen: Once::default(),
                sparql: Once::default(),
            }),
        }
    }

    /// Undoes one commit on the working state, without recording changes: afterwards the state
    /// equals the commit's parent. Deltas are complete (every attribute of an added or removed
    /// node or edge is listed), so restoring removed nodes, then edges, then attributes, and
    /// finally dropping the nodes the commit added reproduces the parent exactly. Every touched
    /// adjacency bucket and edge-attribute bucket is rebuilt once: `O(changes · log changes +
    /// sizes of the touched buckets)`.
    fn undo(&mut self, delta: &CommitDelta, names: &NamesView) {
        let ticker = Ticker::new();
        for c in delta.nodes.iter().filter(|c| c.before && !c.after) {
            ticker.tick();
            self.put_node(c.node);
        }
        let directed = self.lineage.directed;
        let mut ops = Vec::with_capacity(2 * delta.edges.len());
        for c in delta.edges.iter() {
            ticker.tick();
            let op = match (c.before, c.after) {
                (Some(w), None) => {
                    self.state.edge_count += 1;
                    BucketOp::Insert(w)
                }
                (None, Some(_)) => {
                    self.state.edge_count -= 1;
                    BucketOp::Remove
                }
                (Some(w), Some(_)) => BucketOp::Reweigh(w),
                (None, None) => continue,
            };
            push_edge_ops(&mut ops, directed, (c.u, c.v), op);
        }
        self.apply_bucket_ops(ops, names);
        for group in delta.node_attrs().chunk_by(|a, b| a.node == b.node) {
            ticker.tick();
            let h = group[0].node;
            let mut map: Attrs = self
                .state
                .node_attr_map(h)
                .map(|m| (**m).clone())
                .unwrap_or_default();
            for c in group {
                restore(&mut map, &c.key, &c.before);
            }
            self.write_node_attrs(h, Some(Arc::new(map)));
        }
        // Sorted by (u, v, key): the edges of one owner are adjacent.
        for owner in delta.edge_attrs().chunk_by(|a, b| a.u == b.u) {
            let mut maps = Vec::new();
            for group in owner.chunk_by(|a, b| a.v == b.v) {
                ticker.tick();
                let edge = (group[0].u, group[0].v);
                let mut map: Attrs = self
                    .state
                    .edge_attr_map(edge)
                    .map(|m| (**m).clone())
                    .unwrap_or_default();
                for c in group {
                    restore(&mut map, &c.key, &c.before);
                }
                maps.push((edge.1, Some(Arc::new(map))));
            }
            self.write_edge_attrs_of(owner[0].u, &maps);
        }
        for c in delta.nodes.iter().filter(|c| !c.before && c.after) {
            ticker.tick();
            debug_assert!(
                self.state
                    .entry(c.node)
                    .is_some_and(|e| e.out.is_empty() && e.inc.is_empty()),
                "a node added by the commit keeps no edges once the commit is undone"
            );
            let mut copies = CopyStats::default();
            self.state
                .nodes
                .set(c.node as usize, NodeEntry::vacant(), &mut copies);
            self.storage.trie_nodes_copied += copies.copied;
        }
    }

    /// Applies insertions, removals and reweights to adjacency buckets, rebuilding each touched
    /// bucket once. `ops` come in any order and at most once per bucket and neighbor; removals and
    /// reweights name present entries, insertions absent ones.
    fn apply_bucket_ops(&mut self, mut ops: Vec<NeighborOp>, names: &NamesView) {
        let ticker = Ticker::new();
        if ops.is_empty() {
            return;
        }
        cancel::sort_by(&mut ops, |a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
        let same = |a: &NeighborOp, b: &NeighborOp| (a.0, a.1) == (b.0, b.1);
        // Only changes of the same bucket need an order among neighbors.
        let sorted = ops
            .chunk_by(same)
            .map(<[_]>::len)
            .filter(|&n| n > 1)
            .sum::<usize>();
        let order = self.neighbor_order(sorted);
        let before = |x: Handle, y: Handle| match &order {
            NeighborOrder::Ranks(ranks) => ranks[x as usize] < ranks[y as usize],
            NeighborOrder::Names => names.get(x) < names.get(y),
        };
        let mut changes = Vec::new();
        for group in ops.chunk_by_mut(same) {
            ticker.tick();
            match &order {
                _ if group.len() == 1 => {}
                NeighborOrder::Ranks(ranks) => {
                    group.sort_unstable_by_key(|op| ranks[op.2 as usize])
                }
                NeighborOrder::Names => {
                    group.sort_unstable_by(|x, y| names.get(x.2).cmp(names.get(y.2)));
                }
            }
            changes.clear();
            changes.extend(group.iter().map(|&(_, _, n, op)| (n, op)));
            self.change_bucket(group[0].0, group[0].1, &changes, before);
        }
    }
}

/// A change of one entry of a bucket: `(owner, incoming bucket?, neighbor, operation)`.
type NeighborOp = (Handle, bool, Handle, BucketOp);

/// Adds what `op` on the edge `(u, v)` does to the buckets of its ends.
fn push_edge_ops(
    ops: &mut Vec<NeighborOp>,
    directed: bool,
    (u, v): (Handle, Handle),
    op: BucketOp,
) {
    ops.push((u, false, v, op));
    if directed {
        ops.push((v, true, u, op));
    } else if u != v {
        ops.push((v, false, u, op));
    }
}

/// Sets `key` in `map` to `value`, or removes it for `None`.
fn restore(map: &mut Attrs, key: &Arc<str>, value: &Option<Value>) {
    match value {
        Some(v) => {
            map.insert(key.clone(), v.clone());
        }
        None => {
            map.remove(key);
        }
    }
}

/// `map` with the assignments of `sets`, or `None` if it holds them all already (exact value
/// equality), so that the stored map stays shared. `note` hears of each assignment, also of one
/// that changes nothing, with the value before and after it.
fn assigned<'a>(
    map: Option<&Attrs>,
    sets: impl Iterator<Item = (&'a Arc<str>, &'a Value)> + Clone,
    mut note: impl FnMut(Arc<str>, Option<Value>, Option<Value>),
) -> Option<Attrs> {
    let held = |(key, value)| map.and_then(|m| m.get(key)) == Some(value);
    if sets.clone().all(held) {
        for (key, value) in sets {
            note(key.clone(), Some(value.clone()), Some(value.clone()));
        }
        return None;
    }
    let mut map = map.cloned().unwrap_or_default();
    for (key, value) in sets {
        let before = map.insert(key.clone(), value.clone());
        note(key.clone(), before, Some(value.clone()));
    }
    Some(map)
}

/// Whether a batch may remove `key` from `attrs`: it must be set, and be named for the `first`
/// time.
fn check_removal(
    attrs: Option<&Arc<Attrs>>,
    key: &str,
    first: bool,
    target: impl FnOnce() -> AttrTarget,
) -> Result<()> {
    if !attrs.is_some_and(|m| m.contains_key(key)) {
        return Err(Error::AttributeNotFound {
            target: target(),
            key: key.into(),
        });
    }
    if !first {
        return Err(Error::DuplicateAttribute {
            target: target(),
            key: key.into(),
        });
    }
    Ok(())
}

impl Snapshot {
    /// The same content as the root of a history of its own: a new version with this version's
    /// content, message and time, but no parent. `O(1)`; all storage is shared.
    ///
    /// A snapshot keeps the changes of every commit before it, which is what makes time travel,
    /// histories and diffs possible. A line of commits that never ends therefore needs ever
    /// more memory. Starting a new history now and then bounds it: the old commits are freed as
    /// soon as no other snapshot, workspace or index refers to them, and a snapshot kept from
    /// before still opens everything up to it.
    ///
    /// * An index of this version moves to the new version and to its descendants with `at()`
    ///   as if they were descendants of this one; the step itself costs nothing.
    /// * The new history begins here: [`Snapshot::history`], [`Snapshot::as_of`],
    ///   [`Snapshot::ancestor`] and [`crate::revert`] know nothing before it, and content
    ///   present in the root counts as added by it, as for every root. The root's
    ///   [`Snapshot::timestamp`] is the time of this version (its own timestamp or that of its
    ///   nearest timestamped ancestor), so times still never decrease.
    /// * Versions before and after the cut have no common ancestor: [`crate::merge`],
    ///   [`crate::rebase`] and [`crate::common_ancestor`] fail with `UnrelatedLineage`.
    ///   [`crate::diff`] still works; it compares the contents instead.
    ///
    /// Node IDs that the lineage has ever seen stay in its symbol table, so a stream that keeps
    /// inventing new IDs still grows by those.
    ///
    /// ```
    /// use chronograph_core::{Graph, ShortestPaths};
    ///
    /// let mut g = Graph::undirected();
    /// g.add_nodes(["a", "b", "c"])?;
    /// g.add_edges([("a", "b", 5), ("b", "c", 5)])?;
    /// let mut paths = ShortestPaths::build(&g.commit("start"), "a")?;
    /// for tick in 1..=1000 {
    ///     g.set_weight("a", "b", 5 + tick % 7)?;
    ///     let mut now = g.commit_at("", tick as i64)?;
    ///     paths = paths.at(&now)?;
    ///     if tick % 100 == 0 {
    ///         now = now.without_history(); // the last 100 versions at most are kept
    ///         paths = paths.at(&now)?;
    ///         g = now.branch();
    ///     }
    /// }
    /// let last = paths.snapshot();
    /// assert_eq!((last.depth(), last.timestamp()), (0, Some(1000)));
    /// assert_eq!(paths.distance_to("c")?, Some(5 + 1000 % 7 + 5));
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn without_history(&self) -> Snapshot {
        let old = &*self.inner;
        let meta = VersionMeta {
            lineage_id: old.lineage.id,
            seq: old.lineage.next_seq(),
            order: old.lineage.next_order().max(old.meta.order + 1),
            depth: 0,
            parent: None,
            merged: None,
            explained: false,
            continues: old.meta.successor(),
            message: old.meta.message.clone(),
            delta: CommitDelta::default(),
            time: old.meta.time,
            timed: old.meta.timed,
            stamped: true,
            bound: old.meta.bound,
            weight_bound: old.meta.weight_bound,
            commit_id: OnceLock::new(),
            tentative: old.tentative.clone(),
        };
        Snapshot {
            inner: Arc::new(SnapshotInner {
                lineage: old.lineage.clone(),
                tentative: old.tentative.clone(),
                meta: Arc::new(meta),
                state: old.state.clone(),
                lookups: Mutex::new(lookup::lock(&old.lookups).clone()),
                lists_read: AtomicU64::new(old.lists_read.load(Ordering::Relaxed)),
                digest: old.digest.clone(),
                frozen: old.frozen.clone(),
                sparql: old.sparql.clone(),
            }),
        }
    }

    /// The version `target` of this snapshot's history, rebuilt by undoing the commits after it,
    /// newest first, sharing all untouched storage with this snapshot: per commit
    /// `O(changes · log changes)` plus the sizes of the buckets it touches, each rebuilt once.
    /// If `target` is on another branch (a version merged into this history, say), the commits
    /// after the lowest common ancestor are undone, and those that lead from there to `target` are
    /// made again. `target` must share an ancestor with this version.
    pub(crate) fn rewind(&self, target: &Arc<VersionMeta>) -> Snapshot {
        self.rewind_counted(target).0
    }

    /// [`Snapshot::rewind`] with the copy-on-write counters of the rebuild.
    pub(crate) fn rewind_counted(&self, target: &Arc<VersionMeta>) -> (Snapshot, StorageStats) {
        if Arc::ptr_eq(target, &self.inner.meta) {
            return (self.clone(), StorageStats::default());
        }
        let lineage = self.inner.lineage.clone();
        let names = lineage.symbols.view();
        let mut state = self.content();
        // The IDs of an attempt leave the lineage with its last version, but an index that has seen them would
        // go on comparing with their handles (see `lookup`).
        let kept = self.inner.tentative.as_ref().is_none_or(|t| t.is_kept());
        if !kept {
            state.lookups = Lookups::default();
        }
        let mut g = Graph {
            lineage: lineage.clone(),
            parent: None,
            state,
            pending: None,
            dirty: false,
            storage: StorageStats::default(),
            unlocked: false,
            merging: None,
            claims: None,
            tentative: None,
            mode: EditMode::Draft,
        };
        let mut again = Vec::new();
        walk_back(&self.inner.meta, target, |of_self, version| {
            #[cfg(test)]
            work::add(&work::COMMITS_PASSED, 1);
            if of_self {
                g.undo(&version.delta, &names);
            } else {
                again.push(version);
            }
        })
        .expect("the target version shares an ancestor with this one");
        // A delta is complete in both directions, so undoing its inverse makes the commit again.
        for version in again.into_iter().rev() {
            g.undo(&version.delta.inverse(), &names);
        }
        // This restores the content; the bounds are those the version had when committed.
        g.state.bound = target.bound;
        g.state.weight_bound = target.weight_bound;
        let snapshot = Snapshot {
            inner: Arc::new(SnapshotInner {
                lineage,
                tentative: target.tentative.clone(),
                meta: target.clone(),
                lookups: Mutex::new(g.state.lookups.clone()),
                lists_read: AtomicU64::new(0),
                state: g.state,
                digest: Once::default(),
                frozen: Once::default(),
                sparql: Once::default(),
            }),
        };
        (snapshot, g.storage)
    }
}

pub(crate) struct SnapshotInner {
    pub(crate) lineage: Arc<Lineage>,
    /// What a branch of this version starts with (see [`Snapshot::tentatively`]).
    tentative: Option<Arc<Tentative>>,
    pub(crate) meta: Arc<VersionMeta>,
    pub(crate) state: GraphState,
    /// The indexes of `state` that lookups have asked for so far, also after the commit.
    lookups: Mutex<Lookups>,
    /// Content digest, computed on first request.
    digest: Once<[u8; 32]>,
    /// Dense adjacency for the algorithm library, built on first use.
    frozen: Once<Arc<Rows>>,
    /// How many adjacency lists queries have read without it.
    lists_read: AtomicU64,
    /// The SPARQL index of edge keys and annotations, built on first use.
    pub(crate) sparql: Once<Arc<crate::sparql::index::Index>>,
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
    /// This version for an attempt that may fail: the IDs that branches of it intern, and those of the
    /// versions made on them, leave the lineage with the last of these versions, unless somebody else
    /// interned them too, or [`Snapshot::keep_names`] is called on one of them. Whoever holds such a
    /// version, for example a check that refuses it, can go on using it.
    pub(crate) fn tentatively(&self) -> Snapshot {
        let old = &*self.inner;
        Snapshot {
            inner: Arc::new(SnapshotInner {
                lineage: old.lineage.clone(),
                tentative: Some(Arc::new(Tentative::new(old.lineage.clone()))),
                meta: old.meta.clone(),
                state: old.state.clone(),
                lookups: Mutex::new(lookup::lock(&old.lookups).clone()),
                lists_read: AtomicU64::new(old.lists_read.load(Ordering::Relaxed)),
                digest: old.digest.clone(),
                frozen: old.frozen.clone(),
                sparql: old.sparql.clone(),
            }),
        }
    }

    /// The attempt that made this version ([`Snapshot::tentatively`]) has succeeded: its IDs stay.
    pub(crate) fn keep_names(&self) {
        if let Some(tentative) = &self.inner.tentative {
            tentative.keep();
        }
    }

    pub(crate) fn state(&self) -> &GraphState {
        &self.inner.state
    }

    /// Dense adjacency in ID order for the algorithm library, built in `O(n log n + m)` on first
    /// use and kept until the snapshot is dropped.
    pub(crate) fn frozen(&self) -> Frozen {
        let rows = self
            .inner
            .frozen
            .get_or_init(|| Arc::new(Rows::build(self)));
        Frozen::from(rows.clone())
    }

    /// The dense adjacency, if something has built it.
    pub(crate) fn frozen_if_built(&self) -> Option<Frozen> {
        self.inner.frozen.get().cloned().map(Frozen::from)
    }

    /// How many adjacency lists queries have read of this version without its dense adjacency.
    pub(crate) fn lists_read(&self) -> u64 {
        self.inner.lists_read.load(Ordering::Relaxed)
    }

    pub(crate) fn note_lists_read(&self, lists: u64) {
        self.inner.lists_read.fetch_add(lists, Ordering::Relaxed);
    }

    pub(crate) fn meta(&self) -> &VersionMeta {
        &self.inner.meta
    }

    /// The content of this version with all the indexes it has by now.
    fn content(&self) -> GraphState {
        GraphState {
            lookups: self.lookups(),
            ..self.inner.state.clone()
        }
    }

    /// The indexes that this version has by now.
    pub(crate) fn lookups(&self) -> Lookups {
        lookup::lock(&self.inner.lookups).clone()
    }

    /// The content of this version with the indexes of `kinds`, which it keeps.
    pub(crate) fn with_lookups(&self, kinds: &[Kind]) -> GraphState {
        let mut state = self.content();
        if !state.lookups.has_all(kinds) {
            let inner = &*self.inner;
            let mut own = state.lookups.clone();
            lookup::of_version(&mut own, kinds, &state, &inner.meta, &inner.lineage);
            lookup::lock(&inner.lookups).join(&own);
            state.lookups = own;
        }
        state
    }

    /// The content of this version with the indexes of `kinds`. Those that it has not are built for
    /// the caller alone: neither the version nor its lineage keeps anything.
    pub(crate) fn with_own_lookups(&self, kinds: &[Kind]) -> GraphState {
        let mut state = self.content();
        let mut own = state.lookups.clone();
        lookup::apart(&mut own, kinds, &state, &self.inner.lineage);
        state.lookups = own;
        state
    }

    pub(crate) fn names(&self) -> NamesView {
        self.inner.lineage.symbols.view()
    }

    /// The lineage's ID-order rank table if it covers this version, computed on request where
    /// that is worth it (see [`GraphState::ranks`]).
    pub(crate) fn tie_ranks(&self, compute: bool) -> Option<Arc<[u32]>> {
        self.inner.state.ranks(&self.inner.lineage.symbols, compute)
    }

    /// The table of [`Snapshot::tie_ranks`] for these slots.
    pub(crate) fn known_ranks<S: Slots>(&self, slots: S, compute: bool) -> Option<NodeRanks<S>> {
        let table = self.tie_ranks(compute)?;
        let values = slots.select(table);
        Some(PerNode { slots, values })
    }

    /// Ranks of this version's nodes in ID order: from the lineage's table, or of this version's
    /// nodes only (other handles have rank 0) where computing that is not worth it. `O(n log n)`
    /// plus the slots.
    pub(crate) fn node_ranks<S: Slots>(&self, slots: S) -> NodeRanks<S> {
        self.known_ranks(slots, true).unwrap_or_else(|| {
            let mut ranks = slots.array(0u32);
            for (rank, h) in self.sorted_handles(&self.names()).into_iter().enumerate() {
                ranks[h] = rank as u32;
            }
            let values = ranks.values.into();
            PerNode { slots, values }
        })
    }

    pub(crate) fn find(&self, id: &str) -> Option<Handle> {
        self.inner.state.find(&self.inner.lineage.symbols, id)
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
        let ticker = Ticker::new();
        let mut out = Vec::with_capacity(self.inner.meta.depth as usize + 1);
        let mut cur = Some(&*self.inner.meta);
        while let Some(meta) = cur {
            ticker.tick();
            out.push((meta.id(), &*meta.message));
            cur = meta.parent.as_deref();
        }
        out.reverse();
        out
    }

    /// Changes of node `id` along the history of this version, oldest first: one
    /// `(version_id, present_before, present_after)` entry per commit that added or removed it.
    /// Content present in the root version counts as added by the root commit. Empty when the
    /// node never existed on this history. `O(depth · log k)` for commits of `k` changes (a
    /// binary search per commit), plus one lookup in this version for the value at the root
    /// when no commit changed the node.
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
        self.element_history(
            |delta| {
                let i = delta.nodes.binary_search_by_key(&h, |c| c.node).ok()?;
                let c = delta.nodes[i];
                Some((c.before, c.after))
            },
            || self.inner.state.contains(h),
        )
    }

    /// The default value (`false` or `None`) means absent.
    fn element_history<T: Clone + Default + PartialEq>(
        &self,
        change: impl Fn(&CommitDelta) -> Option<(T, T)>,
        current: impl FnOnce() -> T,
    ) -> Vec<(VersionId, T, T)> {
        let ticker = Ticker::new();
        let mut out = Vec::new();
        let mut cur = Some(&*self.inner.meta);
        let mut root = &*self.inner.meta;
        while let Some(meta) = cur {
            ticker.tick();
            if let Some((before, after)) = change(&meta.delta) {
                out.push((meta.id(), before, after));
            }
            root = meta;
            cur = meta.parent.as_deref();
        }
        // The value at the root: before the oldest change, or the current one if none.
        let at_root = out.last().map_or_else(current, |e| e.1.clone());
        if at_root != T::default() {
            out.push((root.id(), T::default(), at_root));
        }
        out.reverse();
        out
    }

    /// Changes of edge `(u, v)` along the history of this version, oldest first: one
    /// `(version_id, weight_before, weight_after)` entry per commit that added, removed or
    /// reweighted it (`None` = absent); an edge present in the root version counts as added by
    /// the root commit. For undirected graphs `(u, v)` and `(v, u)` are the same edge. Empty
    /// when the edge never existed on this history. `O(depth · log k)`, plus one edge lookup in
    /// this version when no commit changed the edge (see [`Snapshot::node_history`]).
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
        match (symbols.lookup(u), symbols.lookup(v)) {
            (Some(hu), Some(hv)) => self.history_of_edge(hu, hv),
            _ => Vec::new(),
        }
    }

    /// [`Snapshot::edge_history`]. The handles need not belong to nodes of this version: they can be
    /// those of a transaction on another branch, which can fail and take their IDs back at any moment.
    pub(crate) fn history_of_edge(
        &self,
        hu: Handle,
        hv: Handle,
    ) -> Vec<(VersionId, Option<u64>, Option<u64>)> {
        let key = self.edge_key(hu, hv);
        self.element_history(
            |delta| {
                let i = delta
                    .edges
                    .binary_search_by_key(&key, |c| (c.u, c.v))
                    .ok()?;
                let c = delta.edges[i];
                Some((c.before, c.after))
            },
            || {
                let state = &self.inner.state;
                if state.contains(hu) && state.contains(hv) {
                    state.edge_weight(hu, hv, &self.names())
                } else {
                    None
                }
            },
        )
    }

    /// SHA-256 digest of the logical content: directedness, node IDs and edges with weights in
    /// a canonical encoding (documented in `docs/format.md`). The commit message, version IDs
    /// and lineage are not part of it, so equal content gives equal digests across lineages
    /// and processes, and different content gives different digests (barring a SHA-256
    /// collision). Computed once per snapshot in `O(n log n + m + bytes)`, then cached.
    /// The bytes hashed include both endpoint IDs for every edge. With attributes, also
    /// allow `O(m log(d + 1))` for searches in attribute buckets of maximum length `d`.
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
        let ticker = Ticker::new();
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
                ticker.tick();
                put(&mut h, n.as_bytes());
            }
            let edges = self.edges();
            h.update(&(edges.len() as u64).to_le_bytes());
            for (u, v, w) in &edges {
                ticker.tick();
                put(&mut h, u.as_bytes());
                put(&mut h, v.as_bytes());
                h.update(&w.to_le_bytes());
            }
            // Attributes extend the encoding only when present, so attribute-free content keeps
            // the digest it always had. The edge list above is self-delimiting, so no content
            // without attributes can encode like content with them.
            if self.inner.state.has_attributes() {
                h.update(b"attributes\0");
                let mut sections = Vec::new();
                crate::codec::encode_attribute_sections(self, &mut sections);
                h.update(&sections);
            }
            // Likewise for the multigraph marker (a multigraph and a simple graph never share a
            // digest, even with equal projections).
            if self.is_multigraph() {
                h.update(b"multigraph\0");
            }
            h.finish()
        })
    }

    /// [`Snapshot::content_digest`] as 64 lowercase hexadecimal characters.
    pub fn content_digest_hex(&self) -> String {
        hex(&self.content_digest())
    }

    /// Canonical key of the edge between handles `hu` and `hv` (undirected: smaller handle first).
    #[inline]
    pub(crate) fn edge_key(&self, hu: Handle, hv: Handle) -> (Handle, Handle) {
        if self.is_directed() || hu <= hv {
            (hu, hv)
        } else {
            (hv, hu)
        }
    }

    /// Whether any node or edge of this version has an attribute.
    pub fn has_attributes(&self) -> bool {
        self.inner.state.has_attributes()
    }

    /// Attributes of node `id` (an empty map if it has none; `NodeNotFound` for unknown nodes).
    pub fn node_attrs(&self, id: &str) -> Result<Arc<Attrs>> {
        let h = self.resolve(id)?;
        Ok(self
            .inner
            .state
            .node_attr_map(h)
            .cloned()
            .unwrap_or_else(empty_attrs))
    }

    /// Attribute `key` of node `id`, `None` if it is not set.
    pub fn node_attr(&self, id: &str, key: &str) -> Result<Option<Value>> {
        Ok(self.node_attrs(id)?.get(key).cloned())
    }

    fn resolve_edge(&self, u: &str, v: &str) -> Result<(Handle, Handle)> {
        let (hu, hv) = (self.resolve(u)?, self.resolve(v)?);
        if self
            .inner
            .state
            .edge_weight(hu, hv, &self.names())
            .is_none()
        {
            return Err(Error::EdgeNotFound(u.into(), v.into()));
        }
        Ok(self.edge_key(hu, hv))
    }

    /// Attributes of edge `(u, v)` (an empty map if it has none; for undirected graphs either
    /// orientation). `NodeNotFound` / `EdgeNotFound` otherwise.
    pub fn edge_attrs(&self, u: &str, v: &str) -> Result<Arc<Attrs>> {
        let edge = self.resolve_edge(u, v)?;
        Ok(self
            .inner
            .state
            .edge_attr_map(edge)
            .cloned()
            .unwrap_or_else(empty_attrs))
    }

    /// Attribute `key` of edge `(u, v)`, `None` if it is not set.
    pub fn edge_attr(&self, u: &str, v: &str, key: &str) -> Result<Option<Value>> {
        Ok(self.edge_attrs(u, v)?.get(key).cloned())
    }

    /// Every node with its attributes, sorted like [`Snapshot::nodes`]. `O(n log n)`.
    pub fn nodes_with_attrs(&self) -> Vec<(Arc<str>, Arc<Attrs>)> {
        let ticker = Ticker::new();
        let names = self.names();
        let state = &self.inner.state;
        self.sorted_handles(&names)
            .into_iter()
            .map(|h| {
                ticker.tick();
                let attrs = state.node_attr_map(h).cloned().unwrap_or_else(empty_attrs);
                (names.arc(h), attrs)
            })
            .collect()
    }

    /// Every edge as `(u, v, weight, attributes)`, sorted like [`Snapshot::edges`].
    /// `O(n log n + m log d)`.
    pub fn edges_with_attrs(&self) -> Vec<AttributedEdge> {
        let ticker = Ticker::new();
        let names = self.names();
        let state = &self.inner.state;
        let mut out = Vec::with_capacity(self.edge_count());
        for h in self.sorted_handles(&names) {
            ticker.tick();
            let hn = names.get(h);
            for a in state.out(h) {
                if self.is_directed() || hn <= names.get(a.node) {
                    let attrs = state
                        .edge_attr_map(self.edge_key(h, a.node))
                        .cloned()
                        .unwrap_or_else(empty_attrs);
                    out.push((names.arc(h), names.arc(a.node), a.weight(), attrs));
                }
            }
        }
        out
    }

    /// Changes of attribute `key` of node `id` along the history of this version, oldest first:
    /// one `(version_id, before, after)` entry per commit that set, changed or removed it
    /// (`None` = not set; removing the node removes its attributes). A value present in the
    /// root version counts as set by the root commit. `O(depth · log k)`, plus one attribute
    /// lookup in this version when no commit changed it.
    ///
    /// ```
    /// use chronograph_core::{Graph, Value};
    ///
    /// let mut g = Graph::directed();
    /// g.add_node("a")?;
    /// g.set_node_attr("a", "level", 1)?;
    /// g.commit("v1");
    /// g.set_node_attr("a", "level", 2)?;
    /// let v2 = g.commit("v2");
    /// let changes: Vec<_> = v2.node_attr_history("a", "level").into_iter().map(|e| (e.1, e.2)).collect();
    /// assert_eq!(changes, [(None, Some(Value::Int(1))), (Some(Value::Int(1)), Some(Value::Int(2)))]);
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn node_attr_history(
        &self,
        id: &str,
        key: &str,
    ) -> Vec<(VersionId, Option<Value>, Option<Value>)> {
        let Some(h) = self.inner.lineage.symbols.lookup(id) else {
            return Vec::new();
        };
        self.element_history(
            |delta| {
                let changes = delta.node_attrs();
                let i = changes
                    .binary_search_by(|c| (c.node, &*c.key).cmp(&(h, key)))
                    .ok()?;
                let c = &changes[i];
                Some((c.before.clone(), c.after.clone()))
            },
            || {
                self.inner
                    .state
                    .node_attr_map(h)
                    .and_then(|m| m.get(key).cloned())
            },
        )
    }

    /// Changes of attribute `key` of edge `(u, v)` along the history of this version, like
    /// [`Snapshot::node_attr_history`] (removing the edge removes its attributes; for undirected
    /// graphs either orientation).
    pub fn edge_attr_history(
        &self,
        u: &str,
        v: &str,
        key: &str,
    ) -> Vec<(VersionId, Option<Value>, Option<Value>)> {
        let symbols = &self.inner.lineage.symbols;
        let (Some(hu), Some(hv)) = (symbols.lookup(u), symbols.lookup(v)) else {
            return Vec::new();
        };
        let edge = self.edge_key(hu, hv);
        self.element_history(
            |delta| {
                let changes = delta.edge_attrs();
                let i = changes
                    .binary_search_by(|c| (c.u, c.v, &*c.key).cmp(&(edge.0, edge.1, key)))
                    .ok()?;
                let c = &changes[i];
                Some((c.before.clone(), c.after.clone()))
            },
            || {
                self.inner
                    .state
                    .edge_attr_map(edge)
                    .and_then(|m| m.get(key).cloned())
            },
        )
    }

    /// Whether this version is `other` or one of its ancestors (always `false` across
    /// lineages). `O(depth difference)` time, constant space.
    pub fn is_ancestor_of(&self, other: &Snapshot) -> bool {
        self.same_lineage(other) && is_descendant(self.meta(), other.meta())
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
        cancel::sort(&mut out);
        out
    }

    /// The nodes in ID order, through the lineage's rank table where that is worth it (see
    /// [`GraphState::ranks`]).
    pub(crate) fn nodes_by_id(&self) -> Vec<Handle> {
        let inner = &*self.inner;
        inner
            .state
            .sorted_nodes(&inner.lineage.symbols, &self.names())
    }

    pub(crate) fn sorted_handles(&self, names: &NamesView) -> Vec<Handle> {
        #[cfg(test)]
        work::add(&work::SORTED_NODE_LISTS, 1);
        let mut hs: Vec<Handle> = self
            .inner
            .state
            .nodes
            .iter()
            .map(|(h, _)| h as Handle)
            .collect();
        cancel::sort_by(&mut hs, |&a, &b| names.get(a).cmp(names.get(b)));
        hs
    }

    /// All edges as `(u, v, weight)` sorted by `(u, v)` in UTF-8 byte order. Undirected
    /// edges are reported once with `u <= v`. `O(n log n + m)`.
    pub fn edges(&self) -> Vec<(Arc<str>, Arc<str>, u64)> {
        let ticker = Ticker::new();
        let names = self.names();
        let mut out = Vec::with_capacity(self.edge_count());
        for h in self.sorted_handles(&names) {
            ticker.tick();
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

    /// Visits every node once, in unspecified order, without allocating (no result list, and
    /// the traversal state lives on the stack). `O(n)`.
    pub fn for_each_node(&self, mut f: impl FnMut(&str)) {
        let names = self.names();
        self.inner
            .state
            .nodes
            .for_each(|h, _| f(names.get(h as Handle)));
    }

    /// Visits every logical edge once as `(u, v, weight)`, in unspecified order, without
    /// allocating. Undirected edges are visited once. `O(n + m)`.
    pub fn for_each_edge(&self, mut f: impl FnMut(&str, &str, u64)) {
        let names = self.names();
        let directed = self.is_directed();
        self.inner.state.nodes.for_each(|h, entry| {
            let h = h as Handle;
            for a in entry.out.view() {
                if directed || h <= a.node {
                    f(names.get(h), names.get(a.node), a.weight());
                }
            }
        });
    }

    /// Starts an independent workspace at exactly this version (`O(1)`, no copying).
    pub fn branch(&self) -> Graph {
        Graph {
            lineage: self.inner.lineage.clone(),
            parent: Some(self.inner.meta.clone()),
            state: self.content(),
            pending: Some(Pending::default()),
            dirty: false,
            storage: StorageStats::default(),
            unlocked: false,
            merging: None,
            claims: None,
            tentative: self.inner.tentative.clone(),
            mode: EditMode::Ordinary,
        }
    }

    /// Diagnostic: how much graph storage this snapshot shares with `other` by pointer (a
    /// bucket counts as shared when its whole array, or its whole block list, is).
    pub fn storage_sharing(&self, other: &Snapshot) -> SharingReport {
        let (leaves, shared_leaves) = self
            .inner
            .state
            .nodes
            .leaf_sharing(&other.inner.state.nodes);
        let mut buckets = 0u64;
        let mut shared_buckets = 0u64;
        for (h, entry) in self.inner.state.nodes.iter() {
            let theirs = other.inner.state.entry(h as Handle);
            for (mine, other_b) in [
                (&entry.out, theirs.map(|e| &e.out)),
                (&entry.inc, theirs.map(|e| &e.inc)),
            ] {
                if mine.is_empty() {
                    continue;
                }
                buckets += 1;
                if other_b.is_some_and(|o| mine.same_allocation(o)) {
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

/// Heap bytes of one snapshot's graph storage that another snapshot does not share, by kind of
/// allocation (diagnostic; see [`Snapshot::storage_footprint`]). Bytes are what each allocation
/// requests from the allocator, reference counts included and allocator overhead excluded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct StorageFootprint {
    /// Branches of the node trie that are not shared.
    pub trie_branches: u64,
    /// Bytes of those branches.
    pub trie_branch_bytes: u64,
    /// Leaves of the node trie (blocks of node entries) that are not shared.
    pub trie_leaves: u64,
    /// Bytes of those leaves.
    pub trie_leaf_bytes: u64,
    /// Adjacency buckets that are not shared (a flat array, or a block list).
    pub buckets: u64,
    /// Adjacency entries in the arrays of those buckets that are not shared (a chunked bucket
    /// can share most of its blocks).
    pub bucket_entries: u64,
    /// Bytes of those buckets: arrays, block lists and blocks that are not shared.
    pub bucket_bytes: u64,
    /// Bytes of the attribute tries and edge-attribute buckets that are not shared (the
    /// attribute maps themselves are not counted).
    pub attribute_bytes: u64,
    /// Bytes of the version metadata and change sets that this version keeps alive and the other
    /// one does not, if the other version is an ancestor of this one (0 otherwise): of the commits
    /// after it, and of the versions that these merged, with their histories. Attribute keys and
    /// values inside change sets are not counted.
    pub history_bytes: u64,
}

impl StorageFootprint {
    /// Sum of every byte count.
    pub fn total_bytes(&self) -> u64 {
        self.trie_branch_bytes
            + self.trie_leaf_bytes
            + self.bucket_bytes
            + self.attribute_bytes
            + self.history_bytes
    }
}

/// Heap bytes of one commit's metadata and change set (attribute keys and values excluded).
fn history_bytes(meta: &VersionMeta) -> u64 {
    let id = meta.commit_id.get().map_or(0, |id| size_of_val(&**id));
    crate::pvec::arc_bytes::<VersionMeta>()
        + (meta.delta.heap_bytes() + id) as u64
        + meta.message.heap_bytes()
}

impl Snapshot {
    /// Diagnostic: the heap bytes of this snapshot's graph storage that `other` does not share
    /// (an allocation counts unless it is the very allocation `other` holds at the same
    /// position: node handle, direction, trie position). Against a branch's base version this
    /// is what retaining the branch costs, the histories of merged versions included (see
    /// [`StorageFootprint::history_bytes`]); against an empty snapshot it is the whole graph
    /// storage. `O(unshared trie nodes + their slots)`, plus a walk through the versions newer
    /// than the oldest one that only this snapshot keeps.
    pub fn storage_footprint(&self, other: &Snapshot) -> StorageFootprint {
        use crate::pvec::arc_slice_bytes;
        type Nodes = NodeTrie;
        type NodeAttrs = PVec<Option<Arc<Attrs>>>;
        type EdgeAttrs = PVec<Option<EdgeAttrBucket>>;
        let (mine, theirs) = (&self.inner.state, &other.inner.state);
        let mut f = StorageFootprint::default();
        let (branches, leaves) = mine.nodes.unshared_nodes(&theirs.nodes);
        f.trie_branches = branches;
        f.trie_branch_bytes = branches * Nodes::branch_bytes();
        f.trie_leaves = leaves;
        f.trie_leaf_bytes = leaves * Nodes::leaf_bytes();
        theirs.nodes.diff_with(&mine.nodes, |_, old, new| {
            let Some(new) = new else { return };
            for (bucket, before) in [
                (&new.out, old.map(|e| &e.out)),
                (&new.inc, old.map(|e| &e.inc)),
            ] {
                if let Some((entries, bytes)) = bucket.unshared(before) {
                    f.buckets += 1;
                    f.bucket_entries += entries;
                    f.bucket_bytes += bytes;
                }
            }
        });
        let (b, l) = mine.node_attrs.unshared_nodes(&theirs.node_attrs);
        f.attribute_bytes += b * NodeAttrs::branch_bytes() + l * NodeAttrs::leaf_bytes();
        let (b, l) = mine.edge_attrs.unshared_nodes(&theirs.edge_attrs);
        f.attribute_bytes += b * EdgeAttrs::branch_bytes() + l * EdgeAttrs::leaf_bytes();
        theirs
            .edge_attrs
            .diff_with(&mine.edge_attrs, |_, old, new| {
                let Some(Some(new)) = new else { return };
                if !old
                    .and_then(Option::as_ref)
                    .is_some_and(|o| Arc::ptr_eq(new, o))
                {
                    f.attribute_bytes += arc_slice_bytes::<(Handle, Arc<Attrs>)>(new.len());
                }
            });
        if other.is_ancestor_of(self) {
            let kept = kept_beyond(&self.inner.meta, &other.inner.meta);
            f.history_bytes = kept.into_iter().map(|v| history_bytes(v)).sum();
        }
        f
    }
}

#[cfg(test)]
mod tests {
    use super::{earliest_repeat, first_duplicate, radix_sort, tag_positions};

    /// Work counters for internal tests, per thread (so concurrently running tests do not mix).
    pub(crate) mod work {
        use std::cell::Cell;
        use std::thread::LocalKey;

        thread_local! {
            /// Entries written into rebuilt edge-attribute buckets.
            pub(crate) static EDGE_ATTR_ENTRIES_WRITTEN: Cell<usize> = const { Cell::new(0) };
            /// Attributes written into new attribute maps of edges (all entries of each map).
            pub(crate) static EDGE_ATTRS_WRITTEN: Cell<usize> = const { Cell::new(0) };
            /// Comparisons in the search for the attributes of an edge.
            pub(crate) static ATTRIBUTE_MAPS_COMPARED: Cell<usize> = const { Cell::new(0) };
            /// Slots of the ID-rank tables computed for a lineage.
            pub(crate) static RANK_SLOTS: Cell<usize> = const { Cell::new(0) };
            /// Handles put in the order of their IDs for a walk that may stop early.
            pub(crate) static HANDLES_ORDERED: Cell<usize> = const { Cell::new(0) };
            pub(crate) static RANK_COMPARISONS: Cell<usize> = const { Cell::new(0) };
            pub(crate) static ENDPOINT_SEARCHES: Cell<usize> = const { Cell::new(0) };
            /// Slots of the maps from handles to the node indexes of dense views.
            pub(crate) static INDEX_SLOTS: Cell<usize> = const { Cell::new(0) };
            /// Slots of the scratch arrays with a value for each node ([`crate::slots`]).
            pub(crate) static HANDLE_SLOTS: Cell<usize> = const { Cell::new(0) };
            /// Slots of the dense arrays that bulk node insertions build tries from.
            pub(crate) static DENSE_NODE_SLOTS: Cell<usize> = const { Cell::new(0) };
            /// Pending-change entries a transaction moved into its workspace's pending set.
            pub(crate) static PENDING_ENTRIES_MOVED: Cell<usize> = const { Cell::new(0) };
            /// Sorted node lists built for reads (`Snapshot::sorted_handles`).
            pub(crate) static SORTED_NODE_LISTS: Cell<usize> = const { Cell::new(0) };
            /// Parallel-edge records decoded.
            pub(crate) static RECORD_DECODES: Cell<usize> = const { Cell::new(0) };
            /// Version metadata collected into history paths.
            pub(crate) static PATH_ENTRIES: Cell<usize> = const { Cell::new(0) };
            /// Parent links followed between two versions, also by walks that find no connection.
            pub(crate) static LINKS_FOLLOWED: Cell<usize> = const { Cell::new(0) };
            /// Commits undone or made again to rebuild a version.
            pub(crate) static COMMITS_PASSED: Cell<usize> = const { Cell::new(0) };
            /// Persistent-vector iterators created (each allocates its traversal stack).
            pub(crate) static PVEC_ITERATORS: Cell<usize> = const { Cell::new(0) };
            /// Pairs of common versions that a merge has compared to find what it starts from in a statement.
            pub(crate) static STATEMENTS_COMPARED: Cell<usize> = const { Cell::new(0) };
            /// Slots and adjacency entries that differences of two indexes read.
            pub(crate) static DIFF_WORK: Cell<usize> = const { Cell::new(0) };
            /// Views made of adjacency buckets.
            pub(crate) static BUCKET_VIEWS: Cell<usize> = const { Cell::new(0) };
            /// Blocks compared with a position to find the entry there.
            pub(crate) static BLOCKS_COMPARED: Cell<usize> = const { Cell::new(0) };
            /// Variables added to what is in scope in a group of a SPARQL query.
            pub(crate) static SCOPE_VARIABLES: Cell<usize> = const { Cell::new(0) };
            /// Predecessors examined to extract a cycle after a failed topological sort.
            pub(crate) static CYCLE_PROBES: Cell<usize> = const { Cell::new(0) };
        }

        pub(crate) fn add(counter: &'static LocalKey<Cell<usize>>, n: usize) {
            counter.with(|c| c.set(c.get() + n));
        }

        /// The counter's value since the last call, resetting it.
        pub(crate) fn take(counter: &'static LocalKey<Cell<usize>>) -> usize {
            counter.with(|c| c.replace(0))
        }
    }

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
            let mut items: Vec<(u64, usize)> = (0..n).map(|i| (next() & mask, i)).collect();
            let mut expected = items.clone();
            expected.sort_by_key(|&(k, _)| k); // stable: equal keys keep input order
            radix_sort(&mut items);
            assert_eq!(items, expected, "n = {n}");
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn duplicate_positions_beyond_32_bits_are_kept() {
        // Sparse positions of a batch of more than 2^32 pairs: (0, 1) at 1 and again at 2^32,
        // where a 32-bit position would wrap to 0, the position of the distinct pair (0, 0).
        let far = 1usize << 32;
        for filler in [0usize, 5_000] {
            // With enough other keys the radix sort runs instead of the comparison sort.
            let others = (0..filler).map(|i| (2 + i, (1, i as u32)));
            let keys = [(0, (0, 0)), (1, (0, 1))]
                .into_iter()
                .chain(others)
                .chain([(far, (0, 1)), (far + 1, (0, 0))]);
            let mut tagged = tag_positions(keys);
            radix_sort(&mut tagged);
            assert_eq!(earliest_repeat(&tagged), Some(far), "{filler} other keys");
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
