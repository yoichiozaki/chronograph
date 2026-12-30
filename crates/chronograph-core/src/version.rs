//! Lineage metadata: version identifiers, normalized commit deltas and ancestry queries.
//!
//! Every commit allocates one [`VersionMeta`] holding its parent link and the normalized
//! delta from its parent; a merge commit also links to the version it merged. Metadata never
//! references a graph state, so a retained descendant keeps the chain of deltas back to the
//! root (and the chains of merged versions) alive but not the ancestors' materialized graphs.
//! Links point to older commits only (no cycles), and dropping a long chain is iterative.
//! [`crate::Snapshot::without_history`] starts such a chain anew inside the lineage: its root
//! holds the content of an earlier version and remembers only that version's number.

use std::cell::RefCell;
use std::cmp::Ordering as Order;
use std::collections::{BinaryHeap, HashSet};
use std::fmt;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use crate::attrs::Value;
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::lookup::{Change, Place, Recent, Shelf};
use crate::merge::Nodes;
use crate::symbols::{Claims, Handle, SymbolTable};

static NEXT_LINEAGE: AtomicU64 = AtomicU64::new(1);

/// Lineages with their numbers, oldest first.
type Started = Vec<(u64, Weak<Lineage>)>;

thread_local! {
    /// The lineages this thread starts, while a savepoint records them.
    static STARTED: RefCell<Option<Started>> = const { RefCell::new(None) };
}

/// Starts recording the lineages that this thread starts; `false` if that is on already.
pub(crate) fn record_started() -> bool {
    STARTED.with_borrow_mut(|s| s.is_none() && s.replace(Vec::new()).is_none())
}

/// Stops recording and returns the lineages started since.
pub(crate) fn stop_recording() -> Started {
    STARTED.take().unwrap_or_default()
}

/// Gives the numbers of these lineages to the next ones, newest first, until one of them is
/// still in use or was not the last number given out (another thread may have taken one since).
pub(crate) fn take_back(started: &Started) {
    for (id, lineage) in started.iter().rev() {
        let free = lineage.strong_count() == 0
            && NEXT_LINEAGE
                .compare_exchange(id + 1, *id, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok();
        if !free {
            break;
        }
    }
}

/// Shared by every workspace, snapshot and index of one lineage.
pub(crate) struct Lineage {
    pub(crate) id: u64,
    pub(crate) directed: bool,
    /// Whether the lineage is a multigraph (parallel edges; see `multi`).
    pub(crate) multi: bool,
    pub(crate) symbols: SymbolTable,
    /// Indexes for lookups by label and attribute that later versions can start from.
    pub(crate) recent: Recent,
    /// The same for the indexes of SPARQL.
    pub(crate) recent_sparql: Mutex<Shelf<Arc<crate::sparql::index::Index>>>,
    /// See [`Lineage::note_untyped`].
    untyped: AtomicU64,
    next_seq: AtomicU64,
    /// The [`VersionMeta::order`] of the last commit that took the next one.
    newest: AtomicU64,
}

impl Lineage {
    pub(crate) fn new(directed: bool) -> Arc<Self> {
        Lineage::with_kind(directed, false)
    }

    pub(crate) fn with_kind(directed: bool, multi: bool) -> Arc<Self> {
        let lineage = Arc::new(Lineage {
            id: NEXT_LINEAGE.fetch_add(1, Ordering::Relaxed),
            directed,
            multi,
            symbols: SymbolTable::default(),
            recent: Recent::default(),
            recent_sparql: Mutex::default(),
            untyped: AtomicU64::new(0),
            next_seq: AtomicU64::new(0),
            newest: AtomicU64::new(0),
        });
        STARTED.with_borrow_mut(|started| {
            if let Some(started) = started {
                started.push((lineage.id, Arc::downgrade(&lineage)));
            }
        });
        lineage
    }

    /// Notes that a statement has tried so many nodes and relationships for want of an index of types.
    pub(crate) fn note_untyped(&self, tried: u64) {
        if tried > 0 {
            self.untyped.fetch_add(tried, Ordering::Relaxed);
        }
    }

    /// How many were noted so.
    pub(crate) fn untyped(&self) -> u64 {
        self.untyped.load(Ordering::Relaxed)
    }

    pub(crate) fn next_seq(&self) -> u64 {
        self.next_seq.fetch_add(1, Ordering::Relaxed)
    }

    /// The [`VersionMeta::order`] of a commit that is made now. The numbers in between are for merges
    /// and for commits that a repository makes again. They last for 2⁴⁸ commits of a lineage.
    pub(crate) fn next_order(&self) -> u64 {
        const STEP: u64 = 1 << 16;
        self.newest.fetch_add(STEP, Ordering::Relaxed) + STEP
    }

    /// The number of the next commit.
    pub(crate) fn sequence(&self) -> u64 {
        self.next_seq.load(Ordering::Relaxed)
    }

    /// Goes back to a number that [`Lineage::sequence`] returned. Only for a caller that knows
    /// that every version committed since then is gone.
    pub(crate) fn set_sequence(&self, seq: u64) {
        self.next_seq.store(seq, Ordering::Relaxed);
    }
}

/// The identifiers that an attempt interned which may still fail (see [`crate::Snapshot::tentatively`]).
/// Every workspace and every version of the attempt holds this, so with it goes the last one that can
/// contain their handles, and the identifiers leave the lineage. After [`Tentative::keep`] they stay.
pub(crate) struct Tentative {
    lineage: Arc<Lineage>,
    /// Nothing once the identifiers stay.
    claims: Mutex<Option<Claims>>,
}

impl Tentative {
    pub(crate) fn new(lineage: Arc<Lineage>) -> Tentative {
        Tentative {
            lineage,
            claims: Mutex::new(Some(Claims::default())),
        }
    }

    fn claims(&self) -> MutexGuard<'_, Option<Claims>> {
        self.claims.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `intern` with the claims that it has to add to, if there are any.
    pub(crate) fn intern<T>(&self, intern: impl FnOnce(Option<&mut Claims>) -> T) -> T {
        intern(self.claims().as_mut())
    }

    /// Takes over the claims of a transaction that succeeded.
    pub(crate) fn absorb(&self, claims: Claims) {
        match &mut *self.claims() {
            Some(all) => all.absorb(claims),
            None => self.lineage.symbols.keep(claims),
        }
    }

    /// Whether the identifiers stay for good.
    pub(crate) fn is_kept(&self) -> bool {
        self.claims().is_none()
    }

    pub(crate) fn keep(&self) {
        if let Some(claims) = self.claims().take() {
            self.lineage.symbols.keep(claims);
        }
    }
}

impl Drop for Tentative {
    fn drop(&mut self) {
        if let Some(claims) = self.claims().take() {
            self.lineage.symbols.release(claims);
        }
    }
}

/// Opaque version identifier.
///
/// Unique within its lineage for every commit (including empty commits) and unique within the
/// process while the lineage is alive. It is derived from a process-local lineage counter and a
/// per-lineage commit sequence, never from wall-clock time. It is not stable across processes
/// and is not backed by durable storage.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VersionId {
    lineage: u64,
    seq: u64,
}

impl fmt::Display for VersionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.lineage, self.seq)
    }
}

impl fmt::Debug for VersionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "VersionId({self})")
    }
}

impl VersionId {
    /// The process-local lineage counter part.
    pub(crate) fn lineage(&self) -> u64 {
        self.lineage
    }
}

/// Parses the `Display` form (`"<lineage>:<sequence>"`, decimal without leading zeros);
/// `InvalidArgument` otherwise.
impl std::str::FromStr for VersionId {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let invalid = || Error::InvalidArgument(format!("{s:?} is not a version ID"));
        let number = |part: &str| -> Result<u64> {
            let canonical = !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part == "0" || !part.starts_with('0'));
            if !canonical {
                return Err(invalid());
            }
            part.parse().map_err(|_| invalid())
        };
        let (lineage, seq) = s.split_once(':').ok_or_else(invalid)?;
        Ok(VersionId {
            lineage: number(lineage)?,
            seq: number(seq)?,
        })
    }
}

/// Node membership change (`before != after`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NodeChange {
    pub(crate) node: Handle,
    pub(crate) before: bool,
    pub(crate) after: bool,
}

/// Edge change keyed by `(u, v)`; undirected keys are canonical (`u <= v` by handle).
/// `before != after`; `None` means absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EdgeChange {
    pub(crate) u: Handle,
    pub(crate) v: Handle,
    pub(crate) before: Option<u64>,
    pub(crate) after: Option<u64>,
}

/// Change of one node attribute (`before != after`; `None` means unset).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NodeAttrChange {
    pub(crate) node: Handle,
    pub(crate) key: Arc<str>,
    pub(crate) before: Option<Value>,
    pub(crate) after: Option<Value>,
}

/// Change of one edge attribute; `(u, v)` is the canonical edge key (as in [`EdgeChange`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EdgeAttrChange {
    pub(crate) u: Handle,
    pub(crate) v: Handle,
    pub(crate) key: Arc<str>,
    pub(crate) before: Option<Value>,
    pub(crate) after: Option<Value>,
}

/// What many commits do not have.
#[derive(Default)]
struct Rest {
    /// The attribute changes of nodes by `(node, key)`, and those of edges by `(u, v, key)`.
    node_attrs: Box<[NodeAttrChange]>,
    edge_attrs: Box<[EdgeAttrChange]>,
    /// See [`CommitDelta::own_nodes`] and [`CommitDelta::own_edges`].
    own: Own,
}

/// What an explained merge ([`VersionMeta::explained`]) has changed itself, sorted.
#[derive(Clone, Default)]
pub(crate) struct Own {
    pub(crate) nodes: Box<[Handle]>,
    /// Parallel edges by their ends and keys.
    pub(crate) edges: Box<[ParallelKey]>,
}

/// The ends and the key of a parallel edge.
pub(crate) type ParallelKey = ((Handle, Handle), Arc<str>);

/// Net effect of one commit relative to its parent, sorted by key.
#[derive(Default)]
pub(crate) struct CommitDelta {
    pub(crate) nodes: Box<[NodeChange]>,
    pub(crate) edges: Box<[EdgeChange]>,
    /// `None` if it is empty.
    rest: Option<Box<Rest>>,
}

impl CommitDelta {
    /// All lists sorted by their keys.
    pub(crate) fn new(
        nodes: Vec<NodeChange>,
        edges: Vec<EdgeChange>,
        node_attrs: Vec<NodeAttrChange>,
        edge_attrs: Vec<EdgeAttrChange>,
    ) -> Self {
        let any = !node_attrs.is_empty() || !edge_attrs.is_empty();
        let rest = any.then(|| Rest {
            node_attrs: node_attrs.into(),
            edge_attrs: edge_attrs.into(),
            ..Rest::default()
        });
        CommitDelta {
            nodes: nodes.into(),
            edges: edges.into(),
            rest: rest.map(Box::new),
        }
    }

    /// The delta of a merge that has changed this itself.
    pub(crate) fn with_own(mut self, own: Own) -> Self {
        if !own.nodes.is_empty() || !own.edges.is_empty() {
            self.rest.get_or_insert_default().own = own;
        }
        self
    }

    /// Whether both change the same, whoever has made it.
    pub(crate) fn changes_the_same(&self, other: &CommitDelta) -> bool {
        self.nodes == other.nodes
            && self.edges == other.edges
            && self.node_attrs() == other.node_attrs()
            && self.edge_attrs() == other.edge_attrs()
    }

    pub(crate) fn node_attrs(&self) -> &[NodeAttrChange] {
        self.rest.as_ref().map_or(&[], |rest| &rest.node_attrs)
    }

    pub(crate) fn edge_attrs(&self) -> &[EdgeAttrChange] {
        self.rest.as_ref().map_or(&[], |rest| &rest.edge_attrs)
    }

    /// The changes of attributes, with the values before them.
    pub(crate) fn attrs(&self) -> impl Iterator<Item = Change<'_>> {
        let nodes = self.node_attrs().iter();
        let nodes = nodes.map(|c| (Place::Node(c.node), &c.key, &c.before));
        let edges = self.edge_attrs().iter();
        nodes.chain(edges.map(|c| (Place::Edge(c.u, c.v), &c.key, &c.before)))
    }

    /// The nodes that an explained merge ([`VersionMeta::explained`]) has changed itself, where they
    /// follow from their edges ([`crate::Nodes::Implied`]): those that are there although no commit says
    /// so, or are not, for example because each side has taken another one of their edges. It is not a
    /// part of the change, and it can name nodes that the parent has like this already. Only merges that
    /// [`crate::merge()`] would make otherwise, or refuse, have such nodes.
    pub(crate) fn own_nodes(&self) -> &[Handle] {
        self.rest.as_ref().map_or(&[], |rest| &rest.own.nodes)
    }

    /// The same for the parallel edges of triples and of the reifiers that annotate them
    /// ([`crate::rdf::annotations`]): those whose values are not what the changes of these edges say.
    pub(crate) fn own_edges(&self) -> &[ParallelKey] {
        self.rest.as_ref().map_or(&[], |rest| &rest.own.edges)
    }

    /// The delta that leads back: every change from its result to what was there before.
    pub(crate) fn inverse(&self) -> Self {
        let ticker = Ticker::new();
        let nodes = self.nodes.iter().map(|c| NodeChange {
            before: c.after,
            after: c.before,
            ..*c
        });
        let edges = self.edges.iter().map(|c| EdgeChange {
            before: c.after,
            after: c.before,
            ..*c
        });
        let node_attrs = self.node_attrs().iter().inspect(|_| ticker.tick());
        let node_attrs = node_attrs.map(|c| NodeAttrChange {
            node: c.node,
            key: c.key.clone(),
            before: c.after.clone(),
            after: c.before.clone(),
        });
        let edge_attrs = self.edge_attrs().iter().inspect(|_| ticker.tick());
        let edge_attrs = edge_attrs.map(|c| EdgeAttrChange {
            u: c.u,
            v: c.v,
            key: c.key.clone(),
            before: c.after.clone(),
            after: c.before.clone(),
        });
        CommitDelta::new(
            nodes.collect(),
            edges.collect(),
            node_attrs.collect(),
            edge_attrs.collect(),
        )
    }

    /// Heap bytes of the change lists (attribute keys and values excluded).
    pub(crate) fn heap_bytes(&self) -> usize {
        let rest = self.rest.as_ref().map_or(0, |rest| {
            size_of_val(&**rest)
                + size_of_val(&*rest.node_attrs)
                + size_of_val(&*rest.edge_attrs)
                + size_of_val(&*rest.own.nodes)
                + size_of_val(&*rest.own.edges)
        });
        size_of_val(&*self.nodes) + size_of_val(&*self.edges) + rest
    }
}

/// The text of a commit message, shared by the versions that have the same one. The empty message,
/// which most commits of a stream have, takes no allocation.
#[derive(Clone)]
pub(crate) struct Message(Option<Arc<str>>);

impl From<&str> for Message {
    fn from(text: &str) -> Self {
        Message((!text.is_empty()).then(|| text.into()))
    }
}

impl std::ops::Deref for Message {
    type Target = str;

    fn deref(&self) -> &str {
        self.0.as_deref().unwrap_or("")
    }
}

impl Message {
    /// Heap bytes of the text.
    pub(crate) fn heap_bytes(&self) -> u64 {
        self.0
            .as_ref()
            .map_or(0, |text| crate::pvec::arc_slice_bytes::<u8>(text.len()))
    }
}

/// What every version keeps for as long as a descendant is alive. A stream of commits holds one
/// of these per event, so fields that most commits do not use live behind a pointer.
pub(crate) struct VersionMeta {
    pub(crate) lineage_id: u64,
    pub(crate) seq: u64,
    /// The place of the version in walks through histories with merges: after all that it contains,
    /// and not much later than that. So a walk back from two versions meets soon after their common
    /// history ends. The numbers `seq` would do as well if every version were made when it is
    /// needed; but a repository may load one branch long before another one that has merged it.
    /// A commit that is made now comes after all others; a merge comes right after its two
    /// versions, and so does a commit that a repository adds to versions it has loaded before.
    pub(crate) order: u64,
    pub(crate) depth: u64,
    pub(crate) parent: Option<Arc<VersionMeta>>,
    /// For a merge commit, the version it merged (`theirs` of [`crate::merge`]); `None` for
    /// other commits. It shares an ancestor with `parent`. Not a parent: ancestry, paths and diffs
    /// follow `parent` only. [`contained`] follows both to find the commits a merge brought in, and
    /// so do the base of a merge ([`best_common`]), commit IDs and repositories (see `repo`).
    pub(crate) merged: Option<Arc<VersionMeta>>,
    /// For a merge commit, whether it has the content that [`crate::merge`] or [`crate::merge_with`]
    /// gives it, and every difference between `parent` and `merged` comes from a commit that one of
    /// them alone contains. Then only commits have changed anything, and none of its own is in the
    /// merge, except for [`CommitDelta::own_nodes`] and [`CommitDelta::own_edges`]. True of almost all
    /// merges that these functions have made without a conflict to settle ([`crate::MergeOptions`]); a
    /// repository can hold others, too. How somebody has come to the content does not matter
    /// ([`crate::merge::explain`]), so a version from a repository is like the one that was stored. See
    /// `merge_base`.
    pub(crate) explained: bool,
    /// For a root made by [`crate::Snapshot::without_history`], the version whose content it
    /// took over ([`VersionMeta::successor`]); that version itself is not kept alive.
    pub(crate) continues: Option<NonZeroU64>,
    pub(crate) message: Message,
    pub(crate) delta: CommitDelta,
    /// [`VersionMeta::time`], if there is one (`timed`).
    pub(crate) time: i64,
    pub(crate) timed: bool,
    pub(crate) stamped: bool,
    /// The storage bounds of this version's graph state (`GraphState::bound` and
    /// `weight_bound` when it was committed), restored when the version is rebuilt from a
    /// descendant so that later versions' high-water marks do not leak into it.
    pub(crate) bound: usize,
    pub(crate) weight_bound: u64,
    /// Content-addressed commit ID (see `repo`), computed on first request.
    pub(crate) commit_id: std::sync::OnceLock<Box<[u8; 32]>>,
    /// Keeps the IDs that only this version and those made with it use ([`Tentative`]).
    pub(crate) tentative: Option<Arc<Tentative>>,
}

impl VersionMeta {
    pub(crate) fn id(&self) -> VersionId {
        VersionId {
            lineage: self.lineage_id,
            seq: self.seq,
        }
    }

    /// Effective time: the timestamp of this commit (`stamped`) or of its nearest timestamped
    /// ancestor. Supplied by the caller, never read from a clock, and never decreasing from a
    /// parent to a child.
    pub(crate) fn time(&self) -> Option<i64> {
        self.timed.then_some(self.time)
    }

    /// Caller-supplied commit time, if any.
    pub(crate) fn timestamp(&self) -> Option<i64> {
        self.time().filter(|_| self.stamped)
    }

    /// Whether a walk through histories with merges comes to this version before `other`. It does
    /// if it contains `other`.
    pub(crate) fn is_later_than(&self, other: &VersionMeta) -> bool {
        (self.order, self.seq) > (other.order, other.seq)
    }

    /// For an explained merge, how its nodes came about. It is not known how a merge was made, only
    /// what gives the same: the rule for nodes that are entities of their own, if it does.
    pub(crate) fn made_with(&self) -> Option<Nodes> {
        let entities = self.delta.own_nodes().is_empty() && self.delta.own_edges().is_empty();
        let nodes = if entities {
            Nodes::Explicit
        } else {
            Nodes::Implied
        };
        self.explained.then_some(nodes)
    }

    /// What a root that takes over this version's content stores in `continues`.
    pub(crate) fn successor(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(self.seq + 1)
    }

    /// The version whose content this root took over, if it did.
    pub(crate) fn continued(&self) -> Option<VersionId> {
        self.continues.map(|successor| VersionId {
            lineage: self.lineage_id,
            seq: successor.get() - 1,
        })
    }
}

impl Drop for VersionMeta {
    /// Unlinks uniquely owned ancestors and merged versions one at a time so that dropping a
    /// long history, or a long chain of merges, does not recurse once per commit. Without merge
    /// records nothing is allocated.
    fn drop(&mut self) {
        let mut merged = Vec::new();
        merged.extend(self.merged.take());
        let mut next = self.parent.take();
        loop {
            while let Some(mut meta) = next.and_then(Arc::into_inner) {
                next = meta.parent.take();
                merged.extend(meta.merged.take());
            }
            match merged.pop() {
                Some(m) => next = Some(m),
                None => break,
            }
        }
    }
}

/// The commits that lead from the content of `from` to `to` (both of one lineage), oldest
/// first: those strictly after `from` up to and including `to`, or, when `to` belongs to a
/// history that [`crate::Snapshot::without_history`] started from `from`, those after its root,
/// which changes nothing. `None` if neither is the case. Cost: `O(length of the path)`; a
/// version always has a larger sequence number than its ancestors, which ends the search in
/// histories that do not contain `from`.
pub(crate) fn descendant_path<'a>(
    from: &VersionMeta,
    to: &'a VersionMeta,
) -> Option<Vec<&'a VersionMeta>> {
    let mut path = Vec::with_capacity(to.depth.saturating_sub(from.depth) as usize);
    let ticker = Ticker::new();
    let mut cur = to;
    let found = loop {
        ticker.tick();
        if std::ptr::eq(cur, from) {
            break true;
        }
        match cur.parent.as_deref() {
            _ if cur.seq < from.seq || from.is_later_than(cur) => break false,
            Some(parent) => {
                #[cfg(test)]
                crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
                path.push(cur);
                cur = parent;
            }
            None => break cur.continues.is_some() && cur.continues == from.successor(),
        }
    };
    #[cfg(test)]
    crate::graph::work::add(&crate::graph::work::PATH_ENTRIES, path.len());
    if !found {
        return None;
    }
    path.reverse();
    Some(path)
}

impl Snapshot {
    /// The commits that an index of this version follows to `target` ([`descendant_path`]), or `None`
    /// if `target` is this very version and there is nothing to do. An empty path is something else:
    /// it leads over a cut history ([`Snapshot::without_history`]) to another version with the same
    /// content. `UnrelatedLineage` comes before `NotDescendant`.
    pub(crate) fn path_to<'a>(&self, target: &'a Snapshot) -> Result<Option<Vec<&'a VersionMeta>>> {
        if !self.same_lineage(target) {
            return Err(Error::UnrelatedLineage);
        }
        if self.same_version(target) {
            return Ok(None);
        }
        match descendant_path(self.meta(), target.meta()) {
            Some(path) => Ok(Some(path)),
            None => Err(Error::NotDescendant {
                from: self.version_id().to_string(),
                to: target.version_id().to_string(),
            }),
        }
    }
}

/// Whether `to` is `from` or a descendant of it, by walking parent links: `O(depth(to) -
/// depth(from))` time at most and constant space. Ancestors are older, so the walk also ends at
/// the first version older than `from`.
pub(crate) fn is_descendant(from: &VersionMeta, to: &VersionMeta) -> bool {
    let ticker = Ticker::new();
    let mut cur = to;
    while cur.depth > from.depth && cur.seq > from.seq && cur.is_later_than(from) {
        ticker.tick();
        let Some(parent) = cur.parent.as_deref() else {
            return false;
        };
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
        cur = parent;
    }
    std::ptr::eq(cur, from)
}

/// The lowest common ancestor of `a` and `b` (either one itself when related), `None` if their
/// histories have none. `passed(of_a, version)` is called for every version on the way, newest
/// first on each side.
///
/// A version is newer than its ancestors, so the newer one of two different versions is not an
/// ancestor of the other: the walk always continues from that one. It visits the versions of both
/// sides since the common ancestor, `O(depth(a) + depth(b) - 2 * depth(lca))`. Without one, it
/// ends at a root and visits none that is older than this root, so the history of a version that
/// [`crate::Snapshot::without_history`] cut off is not searched for what came after.
pub(crate) fn walk_back<'a>(
    a: &'a VersionMeta,
    b: &'a VersionMeta,
    mut passed: impl FnMut(bool, &'a VersionMeta),
) -> Option<&'a VersionMeta> {
    let ticker = Ticker::new();
    let (mut x, mut y) = (a, b);
    while !std::ptr::eq(x, y) {
        ticker.tick();
        let of_a = x.seq > y.seq;
        let newer = if of_a { &mut x } else { &mut y };
        passed(of_a, newer);
        *newer = newer.parent.as_deref()?;
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
    }
    Some(x)
}

/// Which of the versions in `from` is the nearest one to `to`, which shares an ancestor with at least
/// one of them, and how many versions [`walk_back`] passes from there. Costs as many steps for each of
/// them, up to a factor.
pub(crate) fn nearest(from: &[&VersionMeta], to: &VersionMeta) -> (usize, u64) {
    let ticker = Ticker::new();
    let distance = |from: &VersionMeta, most: u64| {
        let (mut x, mut y, mut passed) = (from, to, 0);
        while !std::ptr::eq(x, y) {
            ticker.tick();
            if passed == most {
                return None;
            }
            let newer = if x.seq > y.seq { &mut x } else { &mut y };
            *newer = newer.parent.as_deref()?;
            passed += 1;
            #[cfg(test)]
            crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
        }
        Some(passed)
    };
    let mut limits = (0..u64::BITS).map(|bits| 1 << bits);
    let found = limits.find_map(|most| {
        let all = from.iter().enumerate();
        all.filter_map(|(i, from)| Some((distance(from, most)?, i)))
            .min()
    });
    let (passed, i) = found.expect("the versions share an ancestor");
    (i, passed)
}

/// The commits between `a` and `b`: those that lead to each of them from a common starting point,
/// oldest first. That is their lowest common ancestor or, where the history of one of them starts
/// from the other ([`crate::Snapshot::without_history`]), that other version, whose content the
/// new root took over. `None` if they have no such point. The cost is that of the walk to it.
pub(crate) fn paths_between<'a>(
    a: &'a VersionMeta,
    b: &'a VersionMeta,
) -> Option<(Vec<&'a VersionMeta>, Vec<&'a VersionMeta>)> {
    let (mut pa, mut pb) = (Vec::new(), Vec::new());
    let met = walk_back(a, b, |of_a, version| {
        if of_a {
            pa.push(version);
        } else {
            pb.push(version);
        }
    });
    if met.is_none() {
        // The walk ended at the root of one side; the other one must not have moved.
        let (walked, start) = match (pa.is_empty(), pb.is_empty()) {
            (false, true) => (&mut pa, b),
            (true, false) => (&mut pb, a),
            _ => return None,
        };
        let root = walked.pop()?;
        if root.continues.is_none() || root.continues != start.successor() {
            return None;
        }
    }
    #[cfg(test)]
    crate::graph::work::add(&crate::graph::work::PATH_ENTRIES, pa.len() + pb.len());
    pa.reverse();
    pb.reverse();
    Some((pa, pb))
}

/// The path from the lowest common ancestor of `other` and `target` down to `target` (LCA
/// excluded, oldest first), without collecting `other`'s side: the time of [`paths_between`],
/// space for `target`'s side only.
pub(crate) fn path_from_lca<'a>(
    other: &'a VersionMeta,
    target: &'a VersionMeta,
) -> Result<Vec<&'a VersionMeta>> {
    let mut path = Vec::new();
    walk_back(other, target, |of_other, version| {
        if !of_other {
            path.push(version);
        }
    })
    .ok_or(Error::UnrelatedLineage)?;
    #[cfg(test)]
    crate::graph::work::add(&crate::graph::work::PATH_ENTRIES, path.len());
    path.reverse();
    Ok(path)
}

/// The lowest common ancestor of `a` and `b` (either one itself when related), `None` for
/// unrelated histories. Cost: `O(depth(a) + depth(b) - 2 * depth(lca))`.
pub(crate) fn lowest_common_ancestor<'a>(
    a: &'a VersionMeta,
    b: &'a VersionMeta,
) -> Option<&'a VersionMeta> {
    walk_back(a, b, |_, _| ())
}

#[cfg(test)]
thread_local! {
    /// Versions that [`contained`] visited.
    pub(crate) static VERSIONS_SEARCHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Version `version` if `tip` contains it: `tip` itself, one of its ancestors, or a version in
/// the history of a version merged into one of them (parent links and merge records followed
/// recursively); `None` otherwise, also for another lineage. Every link leads to an earlier version
/// ([`VersionMeta::is_later_than`]), so the versions are visited latest first and each once. Those
/// with a smaller number than `version` cannot contain it and are left out: `O(r log w)` for the
/// `r` versions that `tip` contains besides them and a frontier of `w` of these (one per merge
/// whose sides are not joined yet).
pub(crate) fn contained(tip: &VersionMeta, version: VersionId) -> Option<&VersionMeta> {
    if version.lineage != tip.lineage_id || tip.seq < version.seq {
        return None;
    }
    // The version visited next is kept out of the heap while it is the newest one, so that a
    // chain of parents (no merge record on the way) is walked without heap operations.
    let mut frontier = BinaryHeap::new();
    let mut cur = tip;
    // A version reached through several links comes out once per link, in a row.
    let mut last = None;
    let ticker = Ticker::new();
    loop {
        ticker.tick();
        if last != Some(cur.seq) {
            last = Some(cur.seq);
            #[cfg(test)]
            crate::graph::work::add(&VERSIONS_SEARCHED, 1);
            if cur.seq == version.seq {
                return Some(cur);
            }
            if let Some(m) = &cur.merged
                && m.seq >= version.seq
            {
                frontier.push(Newest(m));
            }
            if let Some(p) = &cur.parent
                && p.seq >= version.seq
            {
                if frontier
                    .peek()
                    .is_none_or(|Newest(top)| !top.is_later_than(p))
                {
                    cur = p;
                    continue;
                }
                frontier.push(Newest(p));
            }
        }
        cur = frontier.pop()?.0;
    }
}

/// The versions that `tip` contains (see [`contained`]), newest first and each once, so that every
/// one comes before those it links to. The walk does not go past the versions for which `stop`
/// holds and leaves them out. `O(r log w)` for the `r` versions visited and a frontier of `w` of
/// them.
pub(crate) fn contained_until(
    tip: &Arc<VersionMeta>,
    mut stop: impl FnMut(&VersionMeta) -> bool,
) -> Vec<&Arc<VersionMeta>> {
    let mut found = Vec::new();
    let mut frontier = BinaryHeap::from([Newest(tip)]);
    // A version reached through several links comes out once per link, in a row.
    let mut last = None;
    let ticker = Ticker::new();
    while let Some(Newest(version)) = frontier.pop() {
        ticker.tick();
        if last.replace(version.seq) == Some(version.seq) || stop(version) {
            continue;
        }
        found.push(version);
        let links = [&version.parent, &version.merged];
        frontier.extend(links.into_iter().flatten().map(Newest));
    }
    found
}

/// Whether the histories of `versions` begin at one root. Visits the versions between them and
/// their lowest common ancestor, each once: `O(r log k)` for `r` such versions and `k` given ones.
pub(crate) fn have_one_root<'a>(versions: impl Iterator<Item = &'a Arc<VersionMeta>>) -> bool {
    let mut frontier: BinaryHeap<Newest> = versions.map(Newest).collect();
    let ticker = Ticker::new();
    while let Some(Newest(version)) = frontier.pop() {
        ticker.tick();
        match (frontier.peek(), &version.parent) {
            (None, _) => break,
            // A version that several others descend from comes out once for each, in a row.
            (Some(Newest(next)), _) if Arc::ptr_eq(next, version) => {}
            (_, Some(parent)) => frontier.push(Newest(parent)),
            (_, None) => return false,
        }
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
    }
    true
}

/// The lowest common ancestor of `a` and `b` with the commits that lead from there to `b`, oldest
/// first, if neither of them has merged a version since: then the parents tell everything. `None` at
/// the first merge on the way, and for unrelated histories. The cost is that of [`walk_back`].
pub(crate) fn straight<'a>(
    a: &'a Arc<VersionMeta>,
    b: &'a Arc<VersionMeta>,
) -> Option<(&'a Arc<VersionMeta>, Vec<&'a VersionMeta>)> {
    let (mut x, mut y) = (a, b);
    let mut path: Vec<&VersionMeta> = Vec::new();
    while !Arc::ptr_eq(x, y) {
        let newer = if x.seq > y.seq {
            &mut x
        } else {
            path.push(y);
            &mut y
        };
        if newer.merged.is_some() {
            return None;
        }
        *newer = newer.parent.as_ref()?;
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
    }
    #[cfg(test)]
    crate::graph::work::add(&crate::graph::work::PATH_ENTRIES, path.len());
    path.reverse();
    Some((x, path))
}

/// The best common ancestors of `theirs` and `ours`: the versions that `theirs` and one of `ours`
/// contain (see [`contained`]), and that no other such version contains. One of them, as
/// a rule. There are several where branches have merged each other, neither with the other one's
/// merge, and none where [`crate::Snapshot::without_history`] separated the histories.
pub(crate) fn best_common<'a>(
    ours: &[&'a Arc<VersionMeta>],
    theirs: &'a Arc<VersionMeta>,
) -> Vec<&'a Arc<VersionMeta>> {
    if let &[ours] = ours
        && let Some((base, _)) = straight(ours, theirs)
    {
        return vec![base];
    }
    Meeting::new(ours, theirs).best
}

/// The way back from two versions along their parents alone, to find out whether their lowest common
/// ancestor is their only best common ancestor. That is so if one side has merged nothing since and
/// has not been merged: its commits are a chain, and the other side contains the first of them if
/// it contains any.
struct Chain<'a> {
    heads: [&'a Arc<VersionMeta>; 2],
    at: [&'a Arc<VersionMeta>; 2],
    /// The side that has gone back last.
    side: usize,
    /// The oldest version on the way of each side.
    first: [Option<&'a Arc<VersionMeta>>; 2],
    /// Whether there is a merge on the way of each side.
    merges: [bool; 2],
}

impl<'a> Chain<'a> {
    fn new(heads: [&'a Arc<VersionMeta>; 2]) -> Self {
        Chain {
            heads,
            at: heads,
            side: 0,
            first: [None; 2],
            merges: [false; 2],
        }
    }

    /// Goes on for `turns` turns of the two sides. A side goes back until it is older than the other
    /// one, which may be far. But the walk through both histories has to pass these versions, too.
    /// The ancestor, if it is found and is the only one.
    fn follow(&mut self, mut turns: usize) -> Option<&'a Arc<VersionMeta>> {
        while self.merges != [true; 2] {
            let [x, y] = self.at;
            if Arc::ptr_eq(x, y) {
                let chain = usize::from(self.merges[0]);
                let other = self.heads[1 - chain];
                let is_merged =
                    self.first[chain].is_some_and(|v| contained(other, v.id()).is_some());
                self.merges = [true; 2];
                return (!is_merged).then_some(x);
            }
            let side = usize::from(y.is_later_than(x));
            if side != self.side {
                if turns == 0 {
                    break;
                }
                turns -= 1;
                self.side = side;
            }
            let version = self.at[side];
            if !self.merges[side] {
                self.merges[side] = version.merged.is_some();
                self.first[side] = Some(version);
            }
            self.at[side] = version.parent.as_ref()?;
            #[cfg(test)]
            crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
        }
        None
    }
}

/// The histories of two sides, walked back together until they meet. Every link leads to an older
/// version, so the versions come newest first, and when one is visited it is known which sides
/// contain it.
pub(crate) struct Meeting<'a> {
    frontier: Frontier<(Newest<'a>, u8)>,
    /// The entries of the frontier that only one side has led to.
    open: [usize; 2],
    /// The best common ancestors ([`best_common`]).
    pub(crate) best: Vec<&'a Arc<VersionMeta>>,
    /// The versions visited so far that only the first or only the second side contains, newest first.
    pub(crate) own: [Vec<&'a Arc<VersionMeta>>; 2],
    ticker: Ticker,
}

impl<'a> Meeting<'a> {
    const COMMON: u8 = 3;
    /// Contained in another common version.
    const BEHIND: u8 = 4;

    /// Walks until one side has no version left that the other one does not contain. All common
    /// versions that are still to come are in the history of those found then. `O(r log w)` for the
    /// `r` versions visited and a frontier of `w` of them.
    ///
    /// These are all that are newer than the best common ancestors, and those are far away if one side
    /// began at an old version and the other one has gone on since. So the walk looks along the parents
    /// as well ([`Chain`]), which is much faster.
    pub(crate) fn new(ours: &[&'a Arc<VersionMeta>], theirs: &'a Arc<VersionMeta>) -> Self {
        let mut meeting = Meeting {
            frontier: Frontier::default(),
            open: [0; 2],
            best: Vec::new(),
            own: Default::default(),
            ticker: Ticker::new(),
        };
        ours.iter().for_each(|version| meeting.reach(version, 1));
        meeting.reach(theirs, 2);
        let mut chain = Chain::new([ours[0], theirs]);
        for step in 0.. {
            if meeting.is_done(0) || meeting.is_done(1) {
                break;
            }
            if step % 16 == 8
                && ours.len() == 1
                && let Some(base) = chain.follow(16)
            {
                meeting.best = vec![base];
                break;
            }
            meeting.step();
        }
        meeting
    }

    /// Whether every version that only `side` contains has been visited.
    pub(crate) fn is_done(&self, side: usize) -> bool {
        self.open[side] == 0
    }

    fn reach(&mut self, version: &'a Arc<VersionMeta>, sides: u8) {
        self.frontier.push((Newest(version), sides));
        if sides < Self::COMMON {
            self.open[usize::from(sides) - 1] += 1;
        }
    }

    /// Visits the next version. Only while a side is not done.
    pub(crate) fn step(&mut self) {
        self.ticker.tick();
        #[cfg(test)]
        crate::graph::work::add(&VERSIONS_SEARCHED, 1);
        let (Newest(version), mut sides) = self.frontier.pop().expect("an open entry is left");
        let mut entry = sides;
        loop {
            if entry < Self::COMMON {
                self.open[usize::from(entry) - 1] -= 1;
            }
            sides |= entry;
            // Entries for one version come out in a row.
            match self.frontier.peek() {
                Some(&(Newest(next), also)) if next.seq == version.seq => entry = also,
                _ => break,
            }
            self.frontier.pop();
        }
        if sides < Self::COMMON {
            self.own[usize::from(sides) - 1].push(version);
        } else {
            if sides == Self::COMMON {
                self.best.push(version);
            }
            sides = Self::COMMON | Self::BEHIND;
        }
        for older in [&version.parent, &version.merged].into_iter().flatten() {
            self.reach(older, sides);
        }
    }
}

/// The versions on the line of parents that leads to `tip` that `base` does not contain, oldest
/// first: those after the lowest common ancestor of the two, without those that a merge has brought
/// into `base` since. `UnrelatedLineage` if they have no such ancestor.
pub(crate) fn line_beyond<'a>(
    base: &'a Arc<VersionMeta>,
    tip: &'a Arc<VersionMeta>,
) -> Result<Vec<&'a Arc<VersionMeta>>> {
    let mut merges = false;
    let common = walk_back(base, tip, |of_base, version| {
        merges |= of_base && version.merged.is_some();
    })
    .ok_or(Error::UnrelatedLineage)?;
    let ticker = Ticker::new();
    let mut line = Vec::new();
    let mut version = tip;
    while !std::ptr::eq(&**version, common) {
        ticker.tick();
        line.push(version);
        version = version.parent.as_ref().expect("it leads to the ancestor");
    }
    if merges && !line.is_empty() {
        let beyond = kept_beyond(tip, base);
        let beyond: HashSet<u64> = beyond.into_iter().map(|v| v.seq).collect();
        line.retain(|v| beyond.contains(&v.seq));
    }
    #[cfg(test)]
    crate::graph::work::add(&crate::graph::work::PATH_ENTRIES, line.len());
    line.reverse();
    Ok(line)
}

/// The versions that `tip` keeps alive and `base` does not, newest first and each once: those that
/// parent links and merge records lead to from `tip` but not from `base`. The walk ends when `base`
/// holds everything left ([`Meeting`]).
pub(crate) fn kept_beyond<'a>(
    tip: &'a Arc<VersionMeta>,
    base: &'a Arc<VersionMeta>,
) -> Vec<&'a Arc<VersionMeta>> {
    let mut meeting = Meeting::new(&[tip], base);
    while !meeting.is_done(0) {
        meeting.step();
    }
    let [kept, _] = meeting.own;
    kept
}

/// A heap that keeps its greatest entry apart, so that a chain of parents is walked without heap
/// operations.
struct Frontier<T> {
    /// Not less than any of `rest`.
    next: Option<T>,
    rest: BinaryHeap<T>,
}

impl<T: Ord> Default for Frontier<T> {
    fn default() -> Self {
        Frontier {
            next: None,
            rest: BinaryHeap::new(),
        }
    }
}

impl<T: Ord> Frontier<T> {
    fn push(&mut self, mut entry: T) {
        match &mut self.next {
            Some(next) => {
                if *next < entry {
                    std::mem::swap(next, &mut entry);
                }
                self.rest.push(entry);
            }
            None if self.rest.peek().is_none_or(|top| *top <= entry) => self.next = Some(entry),
            None => self.rest.push(entry),
        }
    }

    fn peek(&self) -> Option<&T> {
        self.next.as_ref().or_else(|| self.rest.peek())
    }

    fn pop(&mut self) -> Option<T> {
        self.next.take().or_else(|| self.rest.pop())
    }
}

/// A version of one lineage in the order of [`VersionMeta::is_later_than`].
struct Newest<'a>(&'a Arc<VersionMeta>);

impl PartialEq for Newest<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.seq == other.0.seq
    }
}

impl Eq for Newest<'_> {}

impl PartialOrd for Newest<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Order> {
        Some(self.cmp(other))
    }
}

impl Ord for Newest<'_> {
    fn cmp(&self, other: &Self) -> Order {
        (self.0.order, self.0.seq).cmp(&(other.0.order, other.0.seq))
    }
}
