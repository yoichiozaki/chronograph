//! Structural comparison of two versions of one lineage.
//!
//! The diff is computed from the normalized commit deltas on the two paths from the lowest
//! common ancestor (LCA) to each version: for every touched key, the value at each side is the
//! last `after` on that side's path, or the common LCA value (the first `before`) if that side
//! never touched the key. Cost: `O(P + K log K)` where `P` is the number of delta entries on
//! both paths and `K` the number of reported changes (output sorting). No graph is scanned.

use std::collections::HashMap;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::symbols::Handle;
use crate::version::{VersionId, VersionMeta, lowest_common_ancestor, paths_from_lca};

/// Net structural difference `old → new`. All lists are sorted by external IDs in UTF-8 byte
/// order; undirected edges are reported with `u <= v`.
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
}

impl GraphDiff {
    /// Whether both versions have identical logical content.
    pub fn is_empty(&self) -> bool {
        self.added_nodes.is_empty()
            && self.removed_nodes.is_empty()
            && self.added_edges.is_empty()
            && self.removed_edges.is_empty()
            && self.weight_changes.is_empty()
    }

    /// Total number of reported changes.
    pub fn len(&self) -> usize {
        self.added_nodes.len()
            + self.removed_nodes.len()
            + self.added_edges.len()
            + self.removed_edges.len()
            + self.weight_changes.len()
    }
}

type NodeSide = HashMap<Handle, (bool, bool)>;
type EdgeSide = HashMap<(Handle, Handle), (Option<u64>, Option<u64>)>;
/// Net change of one edge: `((u, v), before, after)`.
type EdgeNet = ((Handle, Handle), Option<u64>, Option<u64>);

/// Composes commit deltas along a path into first-before / last-after pairs per key.
pub(crate) fn compose(path: &[&VersionMeta]) -> (NodeSide, EdgeSide) {
    let mut nodes = NodeSide::new();
    let mut edges = EdgeSide::new();
    for meta in path {
        for c in meta.delta.nodes.iter() {
            nodes
                .entry(c.node)
                .and_modify(|e| e.1 = c.after)
                .or_insert((c.before, c.after));
        }
        for c in meta.delta.edges.iter() {
            edges
                .entry((c.u, c.v))
                .and_modify(|e| e.1 = c.after)
                .or_insert((c.before, c.after));
        }
    }
    (nodes, edges)
}

fn resolve_sides<K, V>(old: &HashMap<K, (V, V)>, new: &HashMap<K, (V, V)>) -> Vec<(K, V, V)>
where
    K: Copy + Eq + std::hash::Hash,
    V: Copy + PartialEq,
{
    let mut out = Vec::new();
    for (k, &(base, after_old)) in old {
        let at_new = new.get(k).map_or(base, |e| e.1);
        if after_old != at_new {
            out.push((*k, after_old, at_new));
        }
    }
    for (k, &(base, after_new)) in new {
        if !old.contains_key(k) && base != after_new {
            out.push((*k, base, after_new));
        }
    }
    out
}

/// Structural diff `old → new` for any two snapshots of the same lineage (ancestors,
/// descendants, siblings or distant cousins). `diff(a, a)` is empty.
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
    let (path_old, path_new) = paths_from_lca(old.meta(), new.meta())?;
    let (nodes_old, edges_old) = compose(&path_old);
    let (nodes_new, edges_new) = compose(&path_new);
    Ok(assemble(
        old,
        resolve_sides(&nodes_old, &nodes_new),
        resolve_sides(&edges_old, &edges_new),
    ))
}

/// Net changes made on the `theirs` side since its lowest common ancestor with `ours`, that is
/// `diff(ancestor, theirs)` without the ancestor's state being retained: exactly what a merge of
/// `theirs` into `ours` has to apply (see [`crate::merge`] and [`Graph::apply_diff`]).
/// `UnrelatedLineage` for snapshots of different lineages.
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
///
/// [`Graph::apply_diff`]: crate::Graph::apply_diff
pub fn diff_since_common_ancestor(ours: &Snapshot, theirs: &Snapshot) -> Result<GraphDiff> {
    if !ours.same_lineage(theirs) {
        return Err(Error::UnrelatedLineage);
    }
    let (_, path_theirs) = paths_from_lca(ours.meta(), theirs.meta())?;
    let (nodes, edges) = compose(&path_theirs);
    Ok(assemble(theirs, net_changes(nodes), net_changes(edges)))
}

/// The entries of a composed side whose value differs at the end, as `(key, before, after)`.
fn net_changes<K, V: PartialEq>(side: HashMap<K, (V, V)>) -> Vec<(K, V, V)> {
    side.into_iter()
        .filter(|(_, (before, after))| before != after)
        .map(|(k, (before, after))| (k, before, after))
        .collect()
}

/// Builds a sorted [`GraphDiff`] from net per-key changes `(key, before, after)`.
fn assemble(
    snapshot: &Snapshot,
    nodes: Vec<(Handle, bool, bool)>,
    edges: Vec<EdgeNet>,
) -> GraphDiff {
    let names = snapshot.names();
    let directed = snapshot.is_directed();
    let mut d = GraphDiff::default();
    for (h, was, is) in nodes {
        match (was, is) {
            (false, true) => d.added_nodes.push(names.arc(h)),
            (true, false) => d.removed_nodes.push(names.arc(h)),
            _ => {}
        }
    }
    for ((u, v), was, is) in edges {
        let (mut a, mut b) = (names.arc(u), names.arc(v));
        if !directed && a > b {
            std::mem::swap(&mut a, &mut b);
        }
        match (was, is) {
            (None, Some(w)) => d.added_edges.push((a, b, w)),
            (Some(w), None) => d.removed_edges.push((a, b, w)),
            (Some(x), Some(y)) => d.weight_changes.push((a, b, x, y)),
            (None, None) => {}
        }
    }
    d.added_nodes.sort_unstable();
    d.removed_nodes.sort_unstable();
    d.removed_edges
        .sort_unstable_by(|x, y| (&*x.0, &*x.1).cmp(&(&*y.0, &*y.1)));
    d.added_edges
        .sort_unstable_by(|x, y| (&*x.0, &*x.1).cmp(&(&*y.0, &*y.1)));
    d.weight_changes
        .sort_unstable_by(|x, y| (&*x.0, &*x.1).cmp(&(&*y.0, &*y.1)));
    d
}

/// The most recent version that is an ancestor of (or equal to) both snapshots: the branch point
/// of two siblings, or the older version when one descends from the other. `UnrelatedLineage`
/// for snapshots of different lineages. `O(depth(a) + depth(b))` at worst.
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
