//! Applying change sets to workspaces, and three-way merges of versions (see
//! [`Graph::apply_diff`] for the rules).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

use crate::diff::{GraphDiff, diff_since_common_ancestor};
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};

/// One reason a change set cannot be applied (see [`Graph::apply_diff`] and [`merge()`]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Conflict {
    /// The workspace holds a value for the edge that is neither the change's starting value
    /// (`base`) nor its result (`theirs`). `None` means absent.
    Edge {
        /// First endpoint, as listed in the change set.
        u: String,
        /// Second endpoint, as listed in the change set.
        v: String,
        /// Weight the change starts from.
        base: Option<u64>,
        /// Weight found in the workspace.
        ours: Option<u64>,
        /// Weight the change would set.
        theirs: Option<u64>,
    },
    /// The change removes `node`, but the workspace has incident edges the change keeps.
    NodeInUse {
        /// The node to remove.
        node: String,
        /// The incident edges that would remain (`(u, v)`, sorted).
        edges: Vec<(String, String)>,
    },
    /// The change adds or reweights the edge `(u, v)`, but `node` (one of its endpoints) would
    /// not exist.
    MissingEndpoint {
        /// First endpoint, as listed in the change set.
        u: String,
        /// Second endpoint, as listed in the change set.
        v: String,
        /// The missing endpoint.
        node: String,
    },
}

fn weight(w: Option<u64>) -> String {
    w.map_or_else(|| "absent".to_string(), |w| w.to_string())
}

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Conflict::Edge {
                u,
                v,
                base,
                ours,
                theirs,
            } => write!(
                f,
                "edge ({u:?}, {v:?}) is {} here, but the change goes from {} to {}",
                weight(*ours),
                weight(*base),
                weight(*theirs)
            ),
            Conflict::NodeInUse { node, edges } => write!(
                f,
                "node {node:?} cannot be removed: {} incident edge(s) would remain",
                edges.len()
            ),
            Conflict::MissingEndpoint { u, v, node } => {
                write!(
                    f,
                    "edge ({u:?}, {v:?}) needs node {node:?}, which would not exist"
                )
            }
        }
    }
}

/// One edge entry of a change set: `(u, v, before, after)`.
type EdgeEntry<'a> = (&'a str, &'a str, Option<u64>, Option<u64>);

impl Graph {
    /// Applies a change set (usually a [`GraphDiff`] from [`crate::diff`] or
    /// [`crate::diff_since_common_ancestor`]) to the working state with the usual three-way
    /// rule, key by key, where each changed node or edge has a value *before* and *after* the
    /// change (absent/present for nodes, absent or a weight for edges):
    ///
    /// * the workspace already holds the *after* value: nothing to do;
    /// * the workspace holds the *before* value: the change is applied;
    /// * anything else: [`Conflict::Edge`].
    ///
    /// The result must also be a valid graph: an edge the change adds or keeps needs both
    /// endpoints ([`Conflict::MissingEndpoint`]), and a node the change removes must not keep
    /// edges the change does not remove ([`Conflict::NodeInUse`]). Every conflict is collected
    /// before anything is modified: either every change is applied or, with any conflict,
    /// nothing is and [`Error::MergeConflict`] lists all conflicts. Applying the same change set
    /// twice is a no-op the second time. A change set that names a node or an edge twice fails
    /// with `DuplicateNode` / `DuplicateEdge`, an empty node ID with `EmptyNodeId`.
    ///
    /// ```
    /// use chronograph_core::{Graph, diff};
    ///
    /// let mut g = Graph::directed();
    /// g.add_nodes(["a", "b"])?;
    /// let base = g.commit("base");
    /// let mut feature = base.branch();
    /// feature.add_edge("a", "b", 3)?;
    /// let patch = diff(&base, &feature.commit("feature"))?;
    /// let mut other = base.branch();
    /// other.add_node("c")?;
    /// other.apply_diff(&patch)?; // cherry-pick the feature onto another branch
    /// assert_eq!(other.weight("a", "b")?, 3);
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn apply_diff(&mut self, changes: &GraphDiff) -> Result<()> {
        let directed = self.is_directed();
        let key = |u: &str, v: &str| -> (String, String) {
            if directed || u <= v {
                (u.to_string(), v.to_string())
            } else {
                (v.to_string(), u.to_string())
            }
        };

        // The change set itself: every node and edge at most once.
        let mut node_change: HashMap<&str, bool> = HashMap::new();
        for (list, after) in [
            (&changes.added_nodes, true),
            (&changes.removed_nodes, false),
        ] {
            for n in list {
                if n.is_empty() {
                    return Err(Error::EmptyNodeId);
                }
                if node_change.insert(n, after).is_some() {
                    return Err(Error::DuplicateNode(n.to_string()));
                }
            }
        }
        let mut edges: Vec<EdgeEntry<'_>> = Vec::new();
        edges.extend(
            changes
                .added_edges
                .iter()
                .map(|(u, v, w)| (&**u, &**v, None, Some(*w))),
        );
        edges.extend(
            changes
                .removed_edges
                .iter()
                .map(|(u, v, w)| (&**u, &**v, Some(*w), None)),
        );
        edges.extend(
            changes
                .weight_changes
                .iter()
                .map(|(u, v, a, b)| (&**u, &**v, Some(*a), Some(*b))),
        );
        let mut touched: HashSet<(String, String)> = HashSet::with_capacity(edges.len());
        for &(u, v, ..) in &edges {
            if u.is_empty() || v.is_empty() {
                return Err(Error::EmptyNodeId);
            }
            if !touched.insert(key(u, v)) {
                return Err(Error::DuplicateEdge(u.to_string(), v.to_string()));
            }
        }

        // Compare with the workspace and plan.
        let names = self.names_view();
        let current = |u: &str, v: &str| match (self.find(u), self.find(v)) {
            (Some(hu), Some(hv)) => self.state.edge_weight(hu, hv, &names),
            _ => None,
        };
        let exists_after = |n: &str| {
            node_change
                .get(n)
                .copied()
                .unwrap_or_else(|| self.find(n).is_some())
        };
        let mut conflicts = Vec::new();
        let mut conflicting: HashSet<(String, String)> = HashSet::new();
        let mut kept: HashSet<(String, String)> = HashSet::new();
        let (mut remove, mut reweight, mut add) = (Vec::new(), Vec::new(), Vec::new());
        for &(u, v, before, after) in &edges {
            let ours = current(u, v);
            if ours != after && ours != before {
                conflicts.push(Conflict::Edge {
                    u: u.to_string(),
                    v: v.to_string(),
                    base: before,
                    ours,
                    theirs: after,
                });
                conflicting.insert(key(u, v));
                continue;
            }
            if after.is_some() {
                kept.insert(key(u, v));
                if let Some(node) = [u, v].into_iter().find(|n| !exists_after(n)) {
                    conflicts.push(Conflict::MissingEndpoint {
                        u: u.to_string(),
                        v: v.to_string(),
                        node: node.to_string(),
                    });
                    continue;
                }
            }
            if ours == after {
                continue;
            }
            match (ours, after) {
                (Some(_), None) => remove.push((u, v)),
                (Some(_), Some(w)) => reweight.push((u, v, w)),
                (None, Some(w)) => add.push((u, v, w)),
                (None, None) => {}
            }
        }
        let mut add_nodes = Vec::new();
        let mut remove_nodes = Vec::new();
        for n in &changes.added_nodes {
            if self.find(n).is_none() {
                add_nodes.push(&**n);
            }
        }
        for n in &changes.removed_nodes {
            let Some(h) = self.find(n) else { continue };
            let mut incident = self
                .state
                .out(h)
                .iter()
                .map(|a| (h, a.node))
                .collect::<Vec<_>>();
            if directed {
                incident.extend(self.state.inc(h).iter().map(|a| (a.node, h)));
            }
            let remaining: BTreeSet<(String, String)> = incident
                .into_iter()
                .map(|(a, b)| key(names.get(a), names.get(b)))
                .filter(|k| !conflicting.contains(k) && (!touched.contains(k) || kept.contains(k)))
                .collect();
            if remaining.is_empty() {
                remove_nodes.push(&**n);
            } else {
                conflicts.push(Conflict::NodeInUse {
                    node: n.to_string(),
                    edges: remaining.into_iter().collect(),
                });
            }
        }
        if !conflicts.is_empty() {
            return Err(Error::MergeConflict(conflicts));
        }

        // Apply: every batch below is valid by construction; the transaction keeps the call
        // all-or-nothing regardless.
        self.transaction(|g| {
            g.add_nodes(add_nodes)?;
            g.remove_edges(remove)?;
            g.set_weights(reweight)?;
            g.add_edges(add)?;
            g.remove_nodes(remove_nodes)
        })
    }
}

/// Three-way merge: a new commit on top of `ours` (its only parent, so lineages stay trees) that
/// also contains the changes made on `theirs` since the two versions' lowest common ancestor
/// ([`crate::diff_since_common_ancestor`] applied with [`Graph::apply_diff`]). A node or edge
/// changed on one side only takes that side's value, one changed identically on both sides is
/// fine, and one changed differently on both sides is a conflict, as is a combination that is
/// not a valid graph: the call then fails with [`Error::MergeConflict`] listing every
/// [`Conflict`]. `UnrelatedLineage` for snapshots of different lineages. Merging an ancestor of
/// `ours` changes nothing; merging a descendant yields its content.
///
/// ```
/// use chronograph_core::{Graph, merge};
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b", "c"])?;
/// g.add_edge("a", "b", 1)?;
/// let base = g.commit("base");
/// let mut left = base.branch();
/// left.add_edge("b", "c", 2)?;
/// let mut right = base.branch();
/// right.set_weight("a", "b", 5)?;
/// let merged = merge(&left.commit("left"), &right.commit("right"), "merge right into left")?;
/// assert_eq!((merged.weight("a", "b")?, merged.weight("b", "c")?), (5, 2));
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn merge(ours: &Snapshot, theirs: &Snapshot, message: &str) -> Result<Snapshot> {
    let changes = diff_since_common_ancestor(ours, theirs)?;
    let mut g = ours.branch();
    g.apply_diff(&changes)?;
    Ok(g.commit(message))
}
