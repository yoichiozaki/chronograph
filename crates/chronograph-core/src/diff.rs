//! Structural comparison of two versions of one lineage.
//!
//! The diff is computed from the normalized commit deltas on the two paths from the lowest
//! common ancestor (LCA) to each version: for every touched key, the value at each side is the
//! last `after` on that side's path, or the common LCA value (the first `before`) if that side
//! never touched the key. Cost: `O(P + K log K)` where `P` is the number of delta entries on
//! both paths and `K` the number of reported changes (output sorting). No graph is scanned.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

use crate::attrs::{Attrs, Value};
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::order::end_ids;
use crate::pvec::{PVec, Slot};
use crate::symbols::Handle;
use crate::version::{
    CommitDelta, VersionId, VersionMeta, lowest_common_ancestor, path_from_lca, paths_between,
};

/// A node attribute change in a [`GraphDiff`]: `(node, key, old, new)`, `None` = not set.
pub type NodeAttrDiff = (Arc<str>, Arc<str>, Option<Value>, Option<Value>);
/// An edge attribute change in a [`GraphDiff`]: `(u, v, key, old, new)`, `None` = not set.
pub type EdgeAttrDiff = (Arc<str>, Arc<str>, Arc<str>, Option<Value>, Option<Value>);

/// Net structural difference `old → new`. All lists are sorted by external IDs in UTF-8 byte
/// order (attribute changes then by key); undirected edges are reported with `u <= v`.
///
/// Attribute changes are complete: a node or edge that is added or removed also lists every
/// attribute it gains or loses, so a change set can recreate (and [`GraphDiff::inverse`] can
/// restore) attributes, not just structure.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GraphDiff {
    /// Nodes present in `new` but not in `old`.
    pub added_nodes: Vec<Arc<str>>,
    /// Nodes present in `old` but not in `new`.
    pub removed_nodes: Vec<Arc<str>>,
    /// Edges present only in `new`, with their weight.
    pub added_edges: Vec<(Arc<str>, Arc<str>, u64)>,
    /// Edges present only in `old`, with their weight.
    pub removed_edges: Vec<(Arc<str>, Arc<str>, u64)>,
    /// Edges present in both with different weights: `(u, v, old, new)`.
    pub weight_changes: Vec<(Arc<str>, Arc<str>, u64, u64)>,
    /// Node attributes that differ: `(node, key, old, new)`.
    pub node_attr_changes: Vec<NodeAttrDiff>,
    /// Edge attributes that differ: `(u, v, key, old, new)`.
    pub edge_attr_changes: Vec<EdgeAttrDiff>,
}

impl GraphDiff {
    /// Whether both versions have identical logical content.
    pub fn is_empty(&self) -> bool {
        self.added_nodes.is_empty()
            && self.removed_nodes.is_empty()
            && self.added_edges.is_empty()
            && self.removed_edges.is_empty()
            && self.weight_changes.is_empty()
            && self.node_attr_changes.is_empty()
            && self.edge_attr_changes.is_empty()
    }

    /// Total number of reported changes.
    pub fn len(&self) -> usize {
        self.added_nodes.len()
            + self.removed_nodes.len()
            + self.added_edges.len()
            + self.removed_edges.len()
            + self.weight_changes.len()
            + self.node_attr_changes.len()
            + self.edge_attr_changes.len()
    }

    /// The change set that undoes this one: `diff(new, old)` for `diff(old, new)`. Added and
    /// removed entries swap and weight and attribute changes run backwards; nothing else
    /// changes. `O(k)`.
    ///
    /// Applying it undoes an application of `self` that started from every entry's *before*
    /// value. [`crate::Graph::apply_diff`] skips entries that already hold their *after* value,
    /// so on another workspace the inverse can remove content the application did not create:
    /// to undo an application there, invert the actual change `diff(before, after)` instead.
    ///
    /// ```
    /// use chronograph_core::{Graph, diff};
    ///
    /// let mut g = Graph::directed();
    /// g.add_nodes(["a", "b"])?;
    /// let v1 = g.commit("v1");
    /// g.add_edge("a", "b", 3)?;
    /// let v2 = g.commit("v2");
    /// assert_eq!(diff(&v1, &v2)?.inverse(), diff(&v2, &v1)?);
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn inverse(&self) -> GraphDiff {
        let ticker = Ticker::new();
        fn copy<T: Clone>(items: &[T], ticker: &Ticker) -> Vec<T> {
            items.iter().inspect(|_| ticker.tick()).cloned().collect()
        }
        GraphDiff {
            added_nodes: copy(&self.removed_nodes, &ticker),
            removed_nodes: copy(&self.added_nodes, &ticker),
            added_edges: copy(&self.removed_edges, &ticker),
            removed_edges: copy(&self.added_edges, &ticker),
            weight_changes: self
                .weight_changes
                .iter()
                .inspect(|_| ticker.tick())
                .map(|(u, v, old, new)| (u.clone(), v.clone(), *new, *old))
                .collect(),
            node_attr_changes: self
                .node_attr_changes
                .iter()
                .inspect(|_| ticker.tick())
                .map(|(n, k, old, new)| (n.clone(), k.clone(), new.clone(), old.clone()))
                .collect(),
            edge_attr_changes: self
                .edge_attr_changes
                .iter()
                .inspect(|_| ticker.tick())
                .map(|(u, v, k, old, new)| {
                    (u.clone(), v.clone(), k.clone(), new.clone(), old.clone())
                })
                .collect(),
        }
    }

    /// Composes two change sets: the net transition of `self` followed by `next`, sorted like
    /// [`diff`] output (so `diff(a, b).then(&diff(b, c), directed)` equals `diff(a, c)`).
    /// Entries that cancel out disappear. `directed` tells how to match edge keys: for an
    /// undirected graph `(u, v)` and `(v, u)` are the same edge. Applying the result equals
    /// applying `self` and then `next` from a workspace that holds every *before* value of
    /// `self`; elsewhere the three-way rule of [`crate::Graph::apply_diff`] can tell them apart,
    /// because a cancelled entry no longer checks its *before* value.
    /// For multigraphs this assumes complete projections. Use [`Self::then_multigraph`]
    /// if either change set may omit projected edges.
    ///
    /// `IncompatibleDiffs` when `next` does not start where `self` ends (it adds a node that
    /// `self` leaves present, removes one `self` leaves absent, or expects another weight for an
    /// edge than the one `self` leaves), or when either change set lists a key twice. The check
    /// is per key: whether the result is valid for a particular graph is checked when it is
    /// applied ([`crate::Graph::apply_diff`]). When both (`x` then `y`) then `z` and `x` then
    /// (`y` then `z`) are defined they are equal, but the first can be defined when the second
    /// is not, since a cancelled entry no longer constrains what follows it. `O(k log k)`.
    ///
    /// ```
    /// use chronograph_core::{Graph, diff};
    ///
    /// let mut g = Graph::undirected();
    /// g.add_nodes(["a", "b"])?;
    /// let v1 = g.commit("v1");
    /// g.add_edge("a", "b", 3)?;
    /// let v2 = g.commit("v2");
    /// g.set_weight("b", "a", 5)?;
    /// let v3 = g.commit("v3");
    /// let both = diff(&v1, &v2)?.then(&diff(&v2, &v3)?, false)?;
    /// assert_eq!(both, diff(&v1, &v3)?);
    /// assert!(diff(&v1, &v2)?.then(&diff(&v2, &v1)?, false)?.is_empty());
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn then(&self, next: &GraphDiff, directed: bool) -> Result<GraphDiff> {
        self.compose_with(next, directed, false)
    }

    /// Like [`Self::then`], but compose parallel-edge records without their optional
    /// projections. Applying the result to a multigraph recomputes the projected edges.
    pub fn then_multigraph(&self, next: &GraphDiff, directed: bool) -> Result<GraphDiff> {
        self.compose_with(next, directed, true)
    }

    fn compose_with(
        &self,
        next: &GraphDiff,
        directed: bool,
        multigraph: bool,
    ) -> Result<GraphDiff> {
        let first = entries(self, directed, multigraph)?;
        let second = entries(next, directed, multigraph)?;
        let mut out = GraphDiff::default();
        merge_entries(
            first.nodes,
            second.nodes,
            |n, present, before| {
                let what = if *before { "removes" } else { "adds" };
                format!(
                    "the second change set {what} node {n:?}, which the first leaves {}",
                    if *present { "present" } else { "absent" }
                )
            },
            |n, (_, after)| {
                if after {
                    out.added_nodes.push(n)
                } else {
                    out.removed_nodes.push(n)
                }
            },
        )?;
        merge_entries(
            first.edges,
            second.edges,
            |(u, v), held, expected| {
                format!(
                    "edge ({u:?}, {v:?}) is {} after the first change set but the second expects {}",
                    describe(*held),
                    describe(*expected)
                )
            },
            |(u, v), change| match change {
                (None, Some(w)) => out.added_edges.push((u, v, w)),
                (Some(w), None) => out.removed_edges.push((u, v, w)),
                (Some(x), Some(y)) => out.weight_changes.push((u, v, x, y)),
                _ => unreachable!("unchanged edge"),
            },
        )?;
        merge_entries(
            first.node_attrs,
            second.node_attrs,
            |(n, k), held, expected| {
                attr_mismatch(format!("attribute {k:?} of node {n:?}"), held, expected)
            },
            |(n, k), (before, after)| out.node_attr_changes.push((n, k, before, after)),
        )?;
        merge_entries(
            first.edge_attrs,
            second.edge_attrs,
            |(u, v, k), held, expected| {
                attr_mismatch(
                    format!("attribute {k:?} of edge ({u:?}, {v:?})"),
                    held,
                    expected,
                )
            },
            |(u, v, k), (before, after)| out.edge_attr_changes.push((u, v, k, before, after)),
        )?;
        Ok(out)
    }
}

/// A node that an index of another version answers differently for: `(node, old, new)`.
pub type ValueChange<T> = (Arc<str>, T, T);

/// The nodes of both versions whose `value` differs between two tries of one lineage that hold a
/// slot per node, sorted by ID. Reads only the regions that the tries do not share.
pub(crate) fn changed_values<S: Slot, T: PartialEq>(
    (a, old): (&Snapshot, &PVec<S>),
    (b, new): (&Snapshot, &PVec<S>),
    value: impl Fn(Option<&S>) -> T,
) -> Result<Vec<ValueChange<T>>> {
    if !a.same_lineage(b) {
        return Err(Error::UnrelatedLineage);
    }
    let names = a.names();
    let mut out = Vec::new();
    old.diff_with(new, |i, x, y| {
        let (x, y) = (value(x), value(y));
        let h = i as Handle;
        if x != y && a.state().contains(h) && b.state().contains(h) {
            out.push((names.arc(h), x, y));
        }
    });
    out.sort_unstable_by(|x, y| x.0.cmp(&y.0));
    Ok(out)
}

/// Walks both change sets once, in the order of their keys, and hands on what is left of them together.
fn merge_entries<K: Ord, V: PartialEq>(
    first: BTreeMap<K, (V, V)>,
    second: BTreeMap<K, (V, V)>,
    mismatch: impl Fn(&K, &V, &V) -> String,
    mut emit: impl FnMut(K, (V, V)),
) -> Result<()> {
    use std::cmp::Ordering;
    let ticker = Ticker::new();
    let mut a = first.into_iter().peekable();
    let mut b = second.into_iter().peekable();
    loop {
        let order = match (a.peek(), b.peek()) {
            (Some(x), Some(y)) => x.0.cmp(&y.0),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => break,
        };
        ticker.tick();
        let (key, span) = match order {
            Ordering::Less => a.next().unwrap(),
            Ordering::Greater => b.next().unwrap(),
            Ordering::Equal => {
                let (key, (start, held)) = a.next().unwrap();
                let (_, (expected, end)) = b.next().unwrap();
                if held != expected {
                    return Err(Error::IncompatibleDiffs(mismatch(&key, &held, &expected)));
                }
                (key, (start, end))
            }
        };
        if span.0 != span.1 {
            emit(key, span);
        }
    }

    Ok(())
}

fn attr_mismatch(name: String, held: &Option<Value>, expected: &Option<Value>) -> String {
    format!(
        "{name} is {} after the first change set but the second expects {}",
        describe_value(held),
        describe_value(expected)
    )
}

fn describe(w: Option<u64>) -> String {
    match w {
        Some(w) => format!("present with weight {w}"),
        None => "absent".to_string(),
    }
}

fn describe_value(v: &Option<Value>) -> String {
    match v {
        Some(v) => format!("set to {v}"),
        None => "not set".to_string(),
    }
}

/// `(before, after)` of one attribute; `None` = not set.
type AttrSpan = (Option<Value>, Option<Value>);
/// `(u, v, key)` of an edge attribute by external IDs.
type EdgeAttrName = (Arc<str>, Arc<str>, Arc<str>);
/// Net change of one node attribute: `((node, key), before, after)`.
type NodeAttrNet = ((Handle, Arc<str>), Option<Value>, Option<Value>);
/// Net change of one edge attribute: `(((u, v), key), before, after)`.
type EdgeAttrNet = (((Handle, Handle), Arc<str>), Option<Value>, Option<Value>);
type NodeEntries = BTreeMap<Arc<str>, (bool, bool)>;
type EdgeEntries = BTreeMap<(Arc<str>, Arc<str>), (Option<u64>, Option<u64>)>;

/// Per-key view of a change set; undirected keys are ordered `u <= v`.
struct Entries {
    nodes: NodeEntries,
    edges: EdgeEntries,
    node_attrs: BTreeMap<(Arc<str>, Arc<str>), AttrSpan>,
    edge_attrs: BTreeMap<EdgeAttrName, AttrSpan>,
}

/// Per-key `(before, after)` view of a change set; undirected keys are ordered `u <= v`.
fn entries(d: &GraphDiff, directed: bool, multigraph: bool) -> Result<Entries> {
    let ticker = Ticker::new();
    let mut nodes = NodeEntries::new();
    for (list, change) in [
        (&d.added_nodes, (false, true)),
        (&d.removed_nodes, (true, false)),
    ] {
        for n in list {
            ticker.tick();
            if nodes.insert(n.clone(), change).is_some() {
                return Err(Error::IncompatibleDiffs(format!(
                    "node {n:?} appears twice in one change set"
                )));
            }
        }
    }
    let ordered = |u: &Arc<str>, v: &Arc<str>| {
        if directed || u <= v {
            (u.clone(), v.clone())
        } else {
            (v.clone(), u.clone())
        }
    };
    let mut edges = EdgeEntries::new();
    let mut put = |u: &Arc<str>, v: &Arc<str>, change| {
        ticker.tick();
        match edges.insert(ordered(u, v), change) {
            None => Ok(()),
            Some(_) => Err(Error::IncompatibleDiffs(format!(
                "edge ({u:?}, {v:?}) appears twice in one change set"
            ))),
        }
    };
    for (u, v, w) in &d.added_edges {
        put(u, v, (None, Some(*w)))?;
    }
    for (u, v, w) in &d.removed_edges {
        put(u, v, (Some(*w), None))?;
    }
    for (u, v, old, new) in &d.weight_changes {
        put(u, v, (Some(*old), Some(*new)))?;
    }
    let mut node_attrs = BTreeMap::new();
    for (n, k, old, new) in &d.node_attr_changes {
        ticker.tick();
        if node_attrs
            .insert((n.clone(), k.clone()), (old.clone(), new.clone()))
            .is_some()
        {
            return Err(Error::IncompatibleDiffs(format!(
                "attribute {k:?} of node {n:?} appears twice in one change set"
            )));
        }
    }
    let mut edge_attrs = BTreeMap::new();
    for (u, v, k, old, new) in &d.edge_attr_changes {
        ticker.tick();
        let (a, b) = ordered(u, v);
        if multigraph {
            edges.remove(&(a.clone(), b.clone()));
        }
        if edge_attrs
            .insert((a, b, k.clone()), (old.clone(), new.clone()))
            .is_some()
        {
            return Err(Error::IncompatibleDiffs(format!(
                "attribute {k:?} of edge ({u:?}, {v:?}) appears twice in one change set"
            )));
        }
    }
    if multigraph && let Some((u, v)) = edges.keys().next() {
        return Err(Error::IncompatibleDiffs(format!(
            "edge ({u:?}, {v:?}) has no parallel edge change"
        )));
    }
    Ok(Entries {
        nodes,
        edges,
        node_attrs,
        edge_attrs,
    })
}

type NodeSide = HashMap<Handle, (bool, bool)>;
type EdgeSide = HashMap<(Handle, Handle), (Option<u64>, Option<u64>)>;
type NodeAttrSide = HashMap<(Handle, Arc<str>), AttrSpan>;
type EdgeAttrSide = HashMap<((Handle, Handle), Arc<str>), AttrSpan>;
/// Net change of one edge: `((u, v), before, after)`.
type EdgeNet = ((Handle, Handle), Option<u64>, Option<u64>);

/// First-before / last-after pairs per key along a path of commits.
#[derive(Default)]
pub(crate) struct Composed {
    pub(crate) nodes: NodeSide,
    pub(crate) edges: EdgeSide,
    pub(crate) node_attrs: NodeAttrSide,
    pub(crate) edge_attrs: EdgeAttrSide,
}

impl Composed {
    /// Puts a commit in front of the path.
    pub(crate) fn start_with(&mut self, delta: &CommitDelta) {
        for c in delta.nodes.iter() {
            let change = self.nodes.entry(c.node);
            change.or_insert((c.before, c.after)).0 = c.before;
        }
        for c in delta.edges.iter() {
            let change = self.edges.entry((c.u, c.v));
            change.or_insert((c.before, c.after)).0 = c.before;
        }
        for c in delta.node_attrs() {
            let change = self.node_attrs.entry((c.node, c.key.clone()));
            let change = change.or_insert_with(|| (None, c.after.clone()));
            change.0 = c.before.clone();
        }
        for c in delta.edge_attrs() {
            let change = self.edge_attrs.entry(((c.u, c.v), c.key.clone()));
            let change = change.or_insert_with(|| (None, c.after.clone()));
            change.0 = c.before.clone();
        }
    }
}

/// Composes commit deltas along a path into first-before / last-after pairs per node and edge
/// (the structural part, which the incremental indexes need).
pub(crate) fn compose(path: &[&VersionMeta]) -> (NodeSide, EdgeSide) {
    let c = compose_parts(path, false);
    (c.nodes, c.edges)
}

/// [`compose`] including attribute changes.
pub(crate) fn compose_all(path: &[&VersionMeta]) -> Composed {
    compose_parts(path, true)
}

fn compose_parts(path: &[&VersionMeta], attributes: bool) -> Composed {
    let ticker = Ticker::new();
    let mut out = Composed::default();
    for meta in path {
        for c in meta.delta.nodes.iter() {
            ticker.tick();
            out.nodes
                .entry(c.node)
                .and_modify(|e| e.1 = c.after)
                .or_insert((c.before, c.after));
        }
        for c in meta.delta.edges.iter() {
            ticker.tick();
            out.edges
                .entry((c.u, c.v))
                .and_modify(|e| e.1 = c.after)
                .or_insert((c.before, c.after));
        }
        if !attributes {
            continue;
        }
        for c in meta.delta.node_attrs().iter() {
            ticker.tick();
            match out.node_attrs.get_mut(&(c.node, c.key.clone())) {
                Some(e) => e.1 = c.after.clone(),
                None => {
                    out.node_attrs
                        .insert((c.node, c.key.clone()), (c.before.clone(), c.after.clone()));
                }
            }
        }
        for c in meta.delta.edge_attrs().iter() {
            ticker.tick();
            let key = ((c.u, c.v), c.key.clone());
            match out.edge_attrs.get_mut(&key) {
                Some(e) => e.1 = c.after.clone(),
                None => {
                    out.edge_attrs
                        .insert(key, (c.before.clone(), c.after.clone()));
                }
            }
        }
    }
    out
}

/// Classification of the commits between two versions for insertion-only algorithms.
pub(crate) struct PathChanges {
    /// Changed edge keys with their final weight (insertions and non-increasing reweights),
    /// sorted by key; empty when `reason` is set.
    pub(crate) arcs: BTreeMap<(Handle, Handle), u64>,
    /// Nodes added on the path (in path order, deduplicated).
    pub(crate) added_nodes: Vec<Handle>,
    /// Distinct changed logical edges of any kind.
    pub(crate) changed_edges: u64,
    /// First unsupported change, if any (see [`first_loss`]).
    pub(crate) reason: Option<String>,
}

/// The change that a conservative update cannot follow in the commit `meta` on the way to `target`,
/// as a rebuild reason: the removed node with the smallest ID, or else the smallest edge that was
/// removed or whose weight changed in a way that `worse` holds for, `change` being its name.
pub(crate) fn first_loss(
    meta: &VersionMeta,
    target: &Snapshot,
    worse: impl Fn(u64, u64) -> bool,
    [what, change]: [&str; 2],
) -> Option<String> {
    let (names, directed) = (target.names(), target.is_directed());
    let removed = meta.delta.nodes.iter().filter(|c| c.before && !c.after);
    if let Some(node) = removed.map(|c| names.get(c.node)).min() {
        return Some(format!("node {node:?} removed in version {}", meta.id()));
    }
    let lost = meta.delta.edges.iter().filter_map(|c| {
        let before = c.before?;
        if c.after.is_some_and(|after| !worse(before, after)) {
            return None;
        }
        Some((end_ids(&names, directed, (c.u, c.v)), before, c.after))
    });
    lost.min().map(|((u, v), before, after)| match after {
        None => format!("edge ({u:?}, {v:?}) removed in version {}", meta.id()),
        Some(after) => format!(
            "{what} of edge ({u:?}, {v:?}) {change} from {before} to {after} in version {}",
            meta.id()
        ),
    })
}

/// Scans the path once. `weights_matter = false` treats reweights as irrelevant (connectivity).
pub(crate) fn classify(
    path: &[&VersionMeta],
    target: &Snapshot,
    weights_matter: bool,
) -> PathChanges {
    let mut arcs = BTreeMap::new();
    let mut all = HashSet::new();
    let mut added_nodes = Vec::new();
    let mut seen_nodes = HashSet::new();
    let mut reason: Option<String> = None;
    for meta in path {
        if reason.is_none() {
            let heavier = |before, after| weights_matter && after > before;
            reason = first_loss(meta, target, heavier, ["weight", "increased"]);
        }
        for c in meta.delta.nodes.iter() {
            if !c.before && c.after && seen_nodes.insert(c.node) {
                added_nodes.push(c.node);
            }
        }
        for c in meta.delta.edges.iter() {
            all.insert((c.u, c.v));
            if let Some(after) = c.after
                && (c.before.is_none() || weights_matter)
            {
                arcs.insert((c.u, c.v), after);
            }
        }
    }
    if reason.is_some() {
        arcs.clear();
    }
    PathChanges {
        arcs,
        added_nodes,
        changed_edges: all.len() as u64,
        reason,
    }
}

/// Keys whose values differ between two sides composed from a common ancestor, as
/// `(key, value on the old side, value on the new side)`.
pub(crate) fn resolve_sides<K, V>(
    old: &HashMap<K, (V, V)>,
    new: &HashMap<K, (V, V)>,
) -> Vec<(K, V, V)>
where
    K: Clone + Eq + Hash,
    V: Clone + PartialEq,
{
    let ticker = Ticker::new();
    let mut out = Vec::new();
    for (k, (base, after_old)) in old {
        ticker.tick();
        let at_new = new.get(k).map_or(base, |e| &e.1);
        if after_old != at_new {
            out.push((k.clone(), after_old.clone(), at_new.clone()));
        }
    }
    for (k, (base, after_new)) in new {
        ticker.tick();
        if !old.contains_key(k) && base != after_new {
            out.push((k.clone(), base.clone(), after_new.clone()));
        }
    }
    out
}

/// Structural diff `old → new` for any two snapshots of the same lineage (ancestors,
/// descendants, siblings or distant cousins). `diff(a, a)` is empty.
///
/// Computed from the commits between the two versions. Where [`Snapshot::without_history`]
/// separated their histories there is no such path, and the contents are compared like by
/// [`diff_by_content`], unless one of the two is the very version from which the history of the
/// other starts.
///
/// ```
/// use chronograph_core::{Graph, diff};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b", "c"])?;
/// g.add_edge("a", "b", 1)?;
/// let base = g.commit("base");
/// let mut left = base.branch();
/// left.add_edge("b", "c", 2)?;
/// let mut right = base.branch();
/// right.set_weight("a", "b", 5)?;
/// let d = diff(&left.commit("l"), &right.commit("r"))?;
/// assert_eq!(d.removed_edges, vec![("b".into(), "c".into(), 2)]);
/// assert_eq!(d.weight_changes, vec![("a".into(), "b".into(), 1, 5)]);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn diff(old: &Snapshot, new: &Snapshot) -> Result<GraphDiff> {
    if !old.same_lineage(new) {
        return Err(Error::UnrelatedLineage);
    }
    let Some((path_old, path_new)) = paths_between(old.meta(), new.meta()) else {
        return diff_by_content(old, new);
    };
    let a = compose_all(&path_old);
    let b = compose_all(&path_new);
    Ok(assemble(
        old,
        Nets {
            nodes: resolve_sides(&a.nodes, &b.nodes),
            edges: resolve_sides(&a.edges, &b.edges),
            node_attrs: resolve_sides(&a.node_attrs, &b.node_attrs),
            edge_attrs: resolve_sides(&a.edge_attrs, &b.edge_attrs),
        },
    ))
}

/// Structural diff `old → new` by comparing content, for snapshots of any lineages (for example
/// a snapshot and a copy restored with [`Snapshot::from_bytes`]). Same output as [`diff`] for
/// snapshots of one lineage, but `O(n log n + m)`: both versions are read in full instead of
/// composing commit deltas. If either has attributes, add `O(m log(d + 1))` for edge
/// attribute lookups at maximum degree `d`, plus the size of the attributes compared.
/// `RequiresMultigraph` / `RequiresSimpleGraph` if only `old` / only
/// `new` is a multigraph. `DirectednessMismatch` if one graph is directed and the other is
/// not.
///
/// ```
/// use chronograph_core::{Graph, Snapshot, diff, diff_by_content};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b"])?;
/// let v1 = g.commit("v1");
/// g.add_edge("a", "b", 2)?;
/// let v2 = g.commit("v2");
/// let copy = Snapshot::from_bytes(&v1.to_bytes())?; // a new lineage
/// assert_eq!(diff_by_content(&copy, &v2)?, diff(&v1, &v2)?);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn diff_by_content(old: &Snapshot, new: &Snapshot) -> Result<GraphDiff> {
    let ticker = Ticker::new();
    if old.is_directed() != new.is_directed() {
        return Err(Error::DirectednessMismatch);
    }
    if old.is_multigraph() != new.is_multigraph() {
        return Err(if old.is_multigraph() {
            Error::RequiresMultigraph
        } else {
            Error::RequiresSimpleGraph
        });
    }
    let mut d = GraphDiff::default();
    let (a, b) = (old.nodes(), new.nodes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        ticker.tick();
        match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if x == y => {
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) if x < y => {
                d.removed_nodes.push(x.clone());
                i += 1;
            }
            (Some(x), None) => {
                d.removed_nodes.push(x.clone());
                i += 1;
            }
            (_, Some(y)) => {
                d.added_nodes.push(y.clone());
                j += 1;
            }
            (None, None) => unreachable!("loop condition"),
        }
    }
    let (a, b) = (old.edges(), new.edges());
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        ticker.tick();
        let key = |e: &(Arc<str>, Arc<str>, u64)| (e.0.clone(), e.1.clone());
        match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if key(x) == key(y) => {
                if x.2 != y.2 {
                    d.weight_changes.push((x.0.clone(), x.1.clone(), x.2, y.2));
                }
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) if key(x) < key(y) => {
                d.removed_edges.push(x.clone());
                i += 1;
            }
            (Some(x), None) => {
                d.removed_edges.push(x.clone());
                i += 1;
            }
            (_, Some(y)) => {
                d.added_edges.push(y.clone());
                j += 1;
            }
            (None, None) => unreachable!("loop condition"),
        }
    }
    if old.has_attributes() || new.has_attributes() {
        // Both lists are sorted by node, so a merge walk pairs them up.
        let (a, b) = (old.nodes_with_attrs(), new.nodes_with_attrs());
        let empty = Attrs::new();
        let (mut i, mut j) = (0, 0);
        while i < a.len() || j < b.len() {
            ticker.tick();
            let (node, before, after) = match (a.get(i), b.get(j)) {
                (Some(x), Some(y)) if x.0 == y.0 => {
                    i += 1;
                    j += 1;
                    (&x.0, &*x.1, &*y.1)
                }
                (Some(x), Some(y)) if x.0 < y.0 => {
                    i += 1;
                    (&x.0, &*x.1, &empty)
                }
                (Some(x), None) => {
                    i += 1;
                    (&x.0, &*x.1, &empty)
                }
                (_, Some(y)) => {
                    j += 1;
                    (&y.0, &empty, &*y.1)
                }
                (None, None) => unreachable!("loop condition"),
            };
            for (k, x, y) in map_changes(before, after) {
                d.node_attr_changes.push((node.clone(), k, x, y));
            }
        }
        let (a, b) = (old.edges_with_attrs(), new.edges_with_attrs());
        let (mut i, mut j) = (0, 0);
        while i < a.len() || j < b.len() {
            ticker.tick();
            let key = |e: &crate::graph::AttributedEdge| (e.0.clone(), e.1.clone());
            let (edge, before, after) = match (a.get(i), b.get(j)) {
                (Some(x), Some(y)) if key(x) == key(y) => {
                    i += 1;
                    j += 1;
                    (key(x), &*x.3, &*y.3)
                }
                (Some(x), Some(y)) if key(x) < key(y) => {
                    i += 1;
                    (key(x), &*x.3, &empty)
                }
                (Some(x), None) => {
                    i += 1;
                    (key(x), &*x.3, &empty)
                }
                (_, Some(y)) => {
                    j += 1;
                    (key(y), &empty, &*y.3)
                }
                (None, None) => unreachable!("loop condition"),
            };
            for (k, x, y) in map_changes(before, after) {
                d.edge_attr_changes
                    .push((edge.0.clone(), edge.1.clone(), k, x, y));
            }
        }
    }
    Ok(d)
}

/// The keys whose values differ between two attribute maps, in key order.
fn map_changes(a: &Attrs, b: &Attrs) -> Vec<(Arc<str>, Option<Value>, Option<Value>)> {
    let mut out = Vec::new();
    let (mut x, mut y) = (a.iter().peekable(), b.iter().peekable());
    loop {
        match (x.peek(), y.peek()) {
            (Some((ka, va)), Some((kb, vb))) if ka == kb => {
                if va != vb {
                    out.push(((*ka).clone(), Some((*va).clone()), Some((*vb).clone())));
                }
                x.next();
                y.next();
            }
            (Some((ka, va)), Some((kb, _))) if ka < kb => {
                out.push(((*ka).clone(), Some((*va).clone()), None));
                x.next();
            }
            (Some((ka, va)), None) => {
                out.push(((*ka).clone(), Some((*va).clone()), None));
                x.next();
            }
            (_, Some((kb, vb))) => {
                out.push(((*kb).clone(), None, Some((*vb).clone())));
                y.next();
            }
            (None, None) => return out,
        }
    }
}

/// Net changes made on the `theirs` side since its lowest common ancestor with `ours`
/// ([`common_ancestor`]), that is `diff(ancestor, theirs)` without the ancestor's state being
/// retained. `UnrelatedLineage` for snapshots of different lineages.
///
/// This follows the parents alone. A merge starts from a later version if the two have been merged
/// before: [`crate::merge_changes`] tells what it applies.
///
/// ```
/// use chronograph_core::{Graph, diff_since_common_ancestor};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b"])?;
/// let base = g.commit("base");
/// let mut ours = base.branch();
/// ours.add_node("mine")?;
/// let mut theirs = base.branch();
/// theirs.add_edge("a", "b", 4)?;
/// let d = diff_since_common_ancestor(&ours.commit("o"), &theirs.commit("t"))?;
/// assert!(d.added_nodes.is_empty());
/// assert_eq!(d.added_edges, vec![("a".into(), "b".into(), 4)]);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn diff_since_common_ancestor(ours: &Snapshot, theirs: &Snapshot) -> Result<GraphDiff> {
    if !ours.same_lineage(theirs) {
        return Err(Error::UnrelatedLineage);
    }
    let path_theirs = path_from_lca(ours.meta(), theirs.meta())?;
    let side = compose_all(&path_theirs);
    Ok(assemble(
        theirs,
        Nets {
            nodes: net_changes(side.nodes),
            edges: net_changes(side.edges),
            node_attrs: net_changes(side.node_attrs),
            edge_attrs: net_changes(side.edge_attrs),
        },
    ))
}

/// The entries of a composed side whose value differs at the end, as `(key, before, after)`.
pub(crate) fn net_changes<K, V: PartialEq>(side: HashMap<K, (V, V)>) -> Vec<(K, V, V)> {
    side.into_iter()
        .filter(|(_, (before, after))| before != after)
        .map(|(k, (before, after))| (k, before, after))
        .collect()
}

/// The change set of one commit (its delta relative to its parent), named through any snapshot
/// of the same lineage.
pub(crate) fn commit_diff(snapshot: &Snapshot, meta: &VersionMeta) -> GraphDiff {
    let side = compose_all(&[meta]);
    assemble(
        snapshot,
        Nets {
            nodes: net_changes(side.nodes),
            edges: net_changes(side.edges),
            node_attrs: net_changes(side.node_attrs),
            edge_attrs: net_changes(side.edge_attrs),
        },
    )
}

/// Net per-key changes `(key, before, after)` of every kind.
pub(crate) struct Nets {
    pub(crate) nodes: Vec<(Handle, bool, bool)>,
    pub(crate) edges: Vec<EdgeNet>,
    pub(crate) node_attrs: Vec<NodeAttrNet>,
    pub(crate) edge_attrs: Vec<EdgeAttrNet>,
}

/// Builds a sorted [`GraphDiff`] from net per-key changes.
pub(crate) fn assemble(snapshot: &Snapshot, nets: Nets) -> GraphDiff {
    let ticker = Ticker::new();
    let names = snapshot.names();
    let directed = snapshot.is_directed();
    let mut d = GraphDiff::default();
    for (h, was, is) in nets.nodes {
        match (was, is) {
            (false, true) => d.added_nodes.push(names.arc(h)),
            (true, false) => d.removed_nodes.push(names.arc(h)),
            _ => {}
        }
    }
    let ordered = |u: Handle, v: Handle| {
        let (a, b) = (names.arc(u), names.arc(v));
        if !directed && a > b { (b, a) } else { (a, b) }
    };
    for ((u, v), was, is) in nets.edges {
        ticker.tick();
        let (a, b) = ordered(u, v);
        match (was, is) {
            (None, Some(w)) => d.added_edges.push((a, b, w)),
            (Some(w), None) => d.removed_edges.push((a, b, w)),
            (Some(x), Some(y)) => d.weight_changes.push((a, b, x, y)),
            (None, None) => {}
        }
    }
    for ((h, key), was, is) in nets.node_attrs {
        d.node_attr_changes.push((names.arc(h), key, was, is));
    }
    for (((u, v), key), was, is) in nets.edge_attrs {
        ticker.tick();
        let (a, b) = ordered(u, v);
        d.edge_attr_changes.push((a, b, key, was, is));
    }
    cancel::sort(&mut d.added_nodes);
    cancel::sort(&mut d.removed_nodes);
    cancel::sort_by(&mut d.removed_edges, |x, y| {
        (&*x.0, &*x.1).cmp(&(&*y.0, &*y.1))
    });
    cancel::sort_by(&mut d.added_edges, |x, y| {
        (&*x.0, &*x.1).cmp(&(&*y.0, &*y.1))
    });
    cancel::sort_by(&mut d.weight_changes, |x, y| {
        (&*x.0, &*x.1).cmp(&(&*y.0, &*y.1))
    });
    cancel::sort_by(&mut d.node_attr_changes, |x, y| {
        (&*x.0, &*x.1).cmp(&(&*y.0, &*y.1))
    });
    cancel::sort_by(&mut d.edge_attr_changes, |x, y| {
        (&*x.0, &*x.1, &*x.2).cmp(&(&*y.0, &*y.1, &*y.2))
    });
    d
}

/// The most recent version that is an ancestor of (or equal to) both snapshots: the branch point
/// of two siblings, or the older version when one descends from the other. `UnrelatedLineage`
/// for snapshots of different lineages, and for versions whose histories
/// [`Snapshot::without_history`] separated. Visits the versions of both since their common
/// ancestor.
///
/// ```
/// use chronograph_core::{Graph, common_ancestor};
///
/// let mut g = Graph::directed();
/// let base = g.commit("base");
/// let (mut x, mut y) = (base.branch(), base.branch());
/// let (a, b) = (x.commit("a"), y.commit("b"));
/// assert_eq!(common_ancestor(&a, &b)?, base.version_id());
/// assert_eq!(common_ancestor(&a, &base)?, base.version_id());
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn common_ancestor(a: &Snapshot, b: &Snapshot) -> Result<VersionId> {
    if !a.same_lineage(b) {
        return Err(Error::UnrelatedLineage);
    }
    lowest_common_ancestor(a.meta(), b.meta())
        .map(VersionMeta::id)
        .ok_or(Error::UnrelatedLineage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_inverse_merge_is_linear() {
        use std::cell::Cell;
        use std::cmp::Ordering;

        #[derive(Eq, PartialEq)]
        struct Key(usize);
        thread_local! { static COMPARISONS: Cell<usize> = const { Cell::new(0) }; }
        impl Ord for Key {
            fn cmp(&self, other: &Self) -> Ordering {
                COMPARISONS.set(COMPARISONS.get() + 1);
                self.0.cmp(&other.0)
            }
        }
        impl PartialOrd for Key {
            fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
                Some(self.cmp(other))
            }
        }

        for n in [33, 1024] {
            let first = (0..n).map(|i| (Key(i), (false, true))).collect();
            let second = (0..n).map(|i| (Key(i), (true, false))).collect();
            COMPARISONS.set(0);
            merge_entries(
                first,
                second,
                |_, _, _| unreachable!(),
                |_, _| panic!("inverse did not cancel"),
            )
            .unwrap();
            assert!(COMPARISONS.get() <= 2 * n, "{n}: {}", COMPARISONS.get());
        }
    }
}
