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
use std::sync::{Arc, Weak};

use crate::attrs::Value;
use crate::error::{Error, Result};
use crate::symbols::{Handle, SymbolTable};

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
    next_seq: AtomicU64,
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
            next_seq: AtomicU64::new(0),
        });
        STARTED.with_borrow_mut(|started| {
            if let Some(started) = started {
                started.push((lineage.id, Arc::downgrade(&lineage)));
            }
        });
        lineage
    }

    pub(crate) fn next_seq(&self) -> u64 {
        self.next_seq.fetch_add(1, Ordering::Relaxed)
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

/// The attribute changes of one commit: of nodes by `(node, key)`, of edges by `(u, v, key)`.
type AttrDelta = (Box<[NodeAttrChange]>, Box<[EdgeAttrChange]>);

/// Net effect of one commit relative to its parent, sorted by key.
#[derive(Default)]
pub(crate) struct CommitDelta {
    pub(crate) nodes: Box<[NodeChange]>,
    pub(crate) edges: Box<[EdgeChange]>,
    /// `None` for a commit without attribute changes.
    attrs: Option<Box<AttrDelta>>,
}

impl CommitDelta {
    /// All lists sorted by their keys.
    pub(crate) fn new(
        nodes: Vec<NodeChange>,
        edges: Vec<EdgeChange>,
        node_attrs: Vec<NodeAttrChange>,
        edge_attrs: Vec<EdgeAttrChange>,
    ) -> Self {
        CommitDelta {
            nodes: nodes.into(),
            edges: edges.into(),
            attrs: (!node_attrs.is_empty() || !edge_attrs.is_empty())
                .then(|| Box::new((node_attrs.into(), edge_attrs.into()))),
        }
    }

    pub(crate) fn node_attrs(&self) -> &[NodeAttrChange] {
        self.attrs.as_ref().map_or(&[], |a| &a.0)
    }

    pub(crate) fn edge_attrs(&self) -> &[EdgeAttrChange] {
        self.attrs.as_ref().map_or(&[], |a| &a.1)
    }

    /// The delta that leads back: every change from its result to what was there before.
    pub(crate) fn inverse(&self) -> Self {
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
        let node_attrs = self.node_attrs().iter().map(|c| NodeAttrChange {
            node: c.node,
            key: c.key.clone(),
            before: c.after.clone(),
            after: c.before.clone(),
        });
        let edge_attrs = self.edge_attrs().iter().map(|c| EdgeAttrChange {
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
        let attrs = self.attrs.as_ref().map_or(0, |a| {
            size_of_val(&**a) + size_of_val(&*a.0) + size_of_val(&*a.1)
        });
        size_of_val(&*self.nodes) + size_of_val(&*self.edges) + attrs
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
    pub(crate) depth: u64,
    pub(crate) parent: Option<Arc<VersionMeta>>,
    /// For a merge commit, the version it merged (`theirs` of [`crate::merge`]); `None` for
    /// other commits. It shares an ancestor with `parent`. Not a parent: ancestry, paths and diffs
    /// follow `parent` only. [`contained`] follows both to find the commits a merge brought in, and
    /// so do the base of a merge ([`best_common`]), commit IDs and repositories (see `repo`).
    pub(crate) merged: Option<Arc<VersionMeta>>,
    /// For a merge commit, whether the changes of commits explain its content: every value that it
    /// kept from `parent`, where `merged` has another one, was changed by a commit that `parent`
    /// contains and `merged` does not. Merges made by [`crate::merge`] are like that, with rare
    /// exceptions; of others (from a repository, say) it may not be known. See `merge_base`.
    pub(crate) explained: bool,
    /// For a root made by [`crate::Snapshot::without_history`], the version whose content it
    /// took over ([`VersionMeta::successor`]); that version itself is not kept alive.
    pub(crate) continues: Option<NonZeroU64>,
    pub(crate) message: Message,
    pub(crate) delta: CommitDelta,
    /// Effective time: the timestamp of this commit (`stamped`) or of its nearest timestamped
    /// ancestor. Supplied by the caller, never read from a clock, and never decreasing from a
    /// parent to a child.
    pub(crate) time: Option<i64>,
    pub(crate) stamped: bool,
    /// The storage bounds of this version's graph state (`GraphState::bound` and
    /// `weight_bound` when it was committed), restored when the version is rebuilt from a
    /// descendant so that later versions' high-water marks do not leak into it.
    pub(crate) bound: usize,
    pub(crate) weight_bound: u64,
    /// Content-addressed commit ID (see `repo`), computed on first request.
    pub(crate) commit_id: std::sync::OnceLock<Box<[u8; 32]>>,
}

impl VersionMeta {
    pub(crate) fn id(&self) -> VersionId {
        VersionId {
            lineage: self.lineage_id,
            seq: self.seq,
        }
    }

    /// Caller-supplied commit time, if any.
    pub(crate) fn timestamp(&self) -> Option<i64> {
        self.time.filter(|_| self.stamped)
    }

    /// What a root that takes over this version's content stores in `continues`.
    pub(crate) fn successor(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(self.seq + 1)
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
    let mut cur = to;
    let found = loop {
        if std::ptr::eq(cur, from) {
            break true;
        }
        match cur.parent.as_deref() {
            _ if cur.seq < from.seq => break false,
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

/// Whether `to` is `from` or a descendant of it, by walking parent links: `O(depth(to) -
/// depth(from))` time at most and constant space. Ancestors are older, so the walk also ends at
/// the first version older than `from`.
pub(crate) fn is_descendant(from: &VersionMeta, to: &VersionMeta) -> bool {
    let mut cur = to;
    while cur.depth > from.depth && cur.seq > from.seq {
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
    let (mut x, mut y) = (a, b);
    while !std::ptr::eq(x, y) {
        let of_a = x.seq > y.seq;
        let newer = if of_a { &mut x } else { &mut y };
        passed(of_a, newer);
        *newer = newer.parent.as_deref()?;
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
    }
    Some(x)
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
/// recursively); `None` otherwise, also for another lineage. Every link leads to an older commit,
/// which has a smaller sequence number, so the versions are visited newest first, each once,
/// and none older than `version`: `O(r log w)` for the `r` versions at least as new as `version`
/// that `tip` contains and a frontier of `w` of them (one per merge whose sides are not joined
/// yet).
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
    loop {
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
                if frontier.peek().is_none_or(|Newest(top)| top.seq <= p.seq) {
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
    while let Some(Newest(version)) = frontier.pop() {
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
    while let Some(Newest(version)) = frontier.pop() {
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

/// The best common ancestors of `theirs` and `ours`, newest first: the versions that `theirs` and one
/// of `ours` contain (see [`contained`]), and that no other such version contains. One of them, as
/// a rule. There are several where branches have merged each other, neither with the other one's
/// merge, and none where [`crate::Snapshot::without_history`] separated the histories.
///
/// Visits the versions newest first and knows of each which sides contain it, because every link
/// leads to an older version. The walk ends as soon as one side has no version left that the other
/// does not contain, so it does not go through the history of what they have in common.
/// `O(r log w)` for the `r` versions visited and a frontier of `w` of them.
pub(crate) fn best_common<'a>(
    ours: &[&'a Arc<VersionMeta>],
    theirs: &'a Arc<VersionMeta>,
) -> Vec<&'a Arc<VersionMeta>> {
    // Without a merge on the way, this is the walk to the lowest common ancestor.
    if let &[mut x] = ours {
        let mut y = theirs;
        while !Arc::ptr_eq(x, y) {
            let newer = if x.seq > y.seq { &mut x } else { &mut y };
            if newer.merged.is_some() {
                break;
            }
            match &newer.parent {
                Some(parent) => *newer = parent,
                None => return Vec::new(),
            }
            #[cfg(test)]
            crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
        }
        if Arc::ptr_eq(x, y) {
            return vec![x];
        }
    }
    const OURS: usize = 1;
    const THEIRS: usize = 2;
    const COMMON: usize = OURS | THEIRS;
    /// Contained in another common version.
    const BEHIND: usize = 4;
    let mut best = Vec::new();
    let mut frontier = BinaryHeap::from([(Newest(theirs), THEIRS)]);
    frontier.extend(ours.iter().map(|v| (Newest(v), OURS)));
    // Entries of the frontier that only one side led to.
    let mut open = [0, ours.len(), 1];
    while open[OURS] > 0 && open[THEIRS] > 0 {
        let (Newest(version), mut sides) = frontier.pop().expect("an open entry is left");
        #[cfg(test)]
        crate::graph::work::add(&VERSIONS_SEARCHED, 1);
        if sides < COMMON {
            open[sides] -= 1;
        }
        // Entries for one version come out in a row.
        while let Some(&(Newest(next), also)) = frontier.peek()
            && next.seq == version.seq
        {
            if also < COMMON {
                open[also] -= 1;
            }
            sides |= also;
            frontier.pop();
        }
        if sides == COMMON {
            best.push(version);
        }
        if sides >= COMMON {
            sides = COMMON | BEHIND;
        }
        for older in [&version.parent, &version.merged].into_iter().flatten() {
            frontier.push((Newest(older), sides));
            if sides < COMMON {
                open[sides] += 1;
            }
        }
    }
    best
}

/// The versions on the line of parents that leads to `tip` that `base` does not contain, oldest
/// first: those after the lowest common ancestor of the two, without those that a merge has brought
/// into `base` since. `UnrelatedLineage` if they have no such ancestor.
pub(crate) fn line_beyond<'a>(
    base: &'a Arc<VersionMeta>,
    tip: &'a Arc<VersionMeta>,
) -> Result<Vec<&'a VersionMeta>> {
    let mut merges = false;
    let mut line = Vec::new();
    walk_back(base, tip, |of_base, version| {
        if of_base {
            merges |= version.merged.is_some();
        } else {
            line.push(version);
        }
    })
    .ok_or(Error::UnrelatedLineage)?;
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
/// parent links and merge records lead to from `tip` but not from `base`. Every link leads to an
/// older version, so when a version is visited, all links to it have been followed and it is known
/// whether one of them came from `base`. The walk ends when `base` holds everything left:
/// `O(r log w)` for the `r` versions visited and a frontier of `w` of them.
pub(crate) fn kept_beyond<'a>(
    tip: &'a Arc<VersionMeta>,
    base: &'a Arc<VersionMeta>,
) -> Vec<&'a Arc<VersionMeta>> {
    let mut kept = Vec::new();
    let mut frontier = BinaryHeap::from([(Newest(tip), false), (Newest(base), true)]);
    // Entries of the frontier that only links from `tip` led to.
    let mut open = 1;
    while open > 0 {
        let (Newest(version), mut held) = frontier.pop().expect("an open entry is left");
        #[cfg(test)]
        crate::graph::work::add(&VERSIONS_SEARCHED, 1);
        open -= usize::from(!held);
        // Entries for one version come out in a row.
        while let Some((Newest(next), also)) = frontier.peek()
            && next.seq == version.seq
        {
            held |= *also;
            open -= usize::from(!*also);
            frontier.pop();
        }
        if !held {
            kept.push(version);
        }
        for older in [&version.parent, &version.merged].into_iter().flatten() {
            frontier.push((Newest(older), held));
            open += usize::from(!held);
        }
    }
    kept
}

/// A version of one lineage ordered by its sequence number, that is by creation order.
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
        self.0.seq.cmp(&other.0.seq)
    }
}
