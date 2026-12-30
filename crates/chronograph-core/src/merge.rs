//! Applying change sets to workspaces, and three-way merges of versions (see
//! [`Graph::apply_diff`] and [`Graph::apply_diff_with`] for the rules).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use crate::attrs::{Value, check_value};
use crate::cancel::{self, Ticker};
use crate::diff::GraphDiff;
use crate::error::{AttrTarget, Error, Result};
use crate::graph::{Graph, Merging, Snapshot, edge_target, node_target};
use crate::merge_base::{First, incoming};
use crate::rdf::annotations::{self, Reader};
use crate::resolve::{MergeOptions, Theirs};
use crate::version::{CommitDelta, Own, VersionId, best_common};

/// Whether nodes are entities of their own or follow from their edges, for the functions that apply
/// changes with the three-way rule: [`Graph::apply_diff_with`], [`merge_with`],
/// [`merge_changes_with`], [`crate::rebase_with`], [`crate::amend_with`], [`crate::revert_with`] and
/// [`crate::Repository::publish_with`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Nodes {
    /// Nodes are entities of their own. One is there until a change removes it, and removing a node
    /// that the other side links to is a conflict. The functions without this parameter do that.
    #[default]
    Explicit,
    /// Nodes are implied by their edges, as the terms of RDF ([`crate::rdf`]) are by their triples: an
    /// edge brings its ends, and a node goes with its last edge. So only what the two sides have done
    /// with edges and attributes counts, and no conflict is about a node. In RDF, that includes every
    /// annotation of a triple, in whichever form a version keeps it ([`Graph::apply_diff_with`] has the
    /// whole rule).
    Implied,
}

/// One reason a change set cannot be applied (see [`Graph::apply_diff`] and [`merge()`]).
///
/// `base` is the value that the change starts from. Where a merge has none, because the versions that
/// it starts from have changed the element in different ways, it is a value that neither side has:
/// the last one that they had in common, if there is one.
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
    /// The workspace holds a value for the attribute that is neither the change's starting value
    /// (`base`) nor its result (`theirs`). `v` is `None` for a node attribute; `None` values
    /// mean not set.
    Attribute {
        /// The node, or the first endpoint of the edge, as listed in the change set.
        u: String,
        /// The second endpoint for an edge attribute, `None` for a node attribute.
        v: Option<String>,
        /// Attribute key.
        key: String,
        /// Value the change starts from.
        base: Option<Value>,
        /// Value found in the workspace.
        ours: Option<Value>,
        /// Value the change would set.
        theirs: Option<Value>,
    },
    /// The change sets an attribute of a node or edge (`v` is `None` for a node) that would not
    /// exist.
    MissingAttributeTarget {
        /// The node, or the first endpoint of the edge.
        u: String,
        /// The second endpoint for an edge attribute, `None` for a node attribute.
        v: Option<String>,
        /// Attribute key.
        key: String,
    },
    /// The change removes a node or edge (`v` is `None` for a node) whose attributes in the
    /// workspace include some the change does not remove: one side changed the element while the
    /// other deleted it.
    AttributesInUse {
        /// The node, or the first endpoint of the edge.
        u: String,
        /// The second endpoint for an edge, `None` for a node.
        v: Option<String>,
        /// The attributes that would be lost, sorted.
        keys: Vec<String>,
    },
}

fn weight(w: Option<u64>) -> String {
    w.map_or_else(|| "absent".to_string(), |w| w.to_string())
}

fn value(v: &Option<Value>) -> String {
    v.as_ref()
        .map_or_else(|| "not set".to_string(), Value::to_string)
}

fn element(u: &str, v: &Option<String>) -> AttrTarget {
    match v {
        Some(v) => edge_target(u, v),
        None => node_target(u),
    }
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
            Conflict::Attribute {
                u,
                v,
                key,
                base,
                ours,
                theirs,
            } => write!(
                f,
                "attribute {key:?} of {} is {} here, but the change goes from {} to {}",
                element(u, v),
                value(ours),
                value(base),
                value(theirs)
            ),
            Conflict::MissingAttributeTarget { u, v, key } => write!(
                f,
                "attribute {key:?} needs {}, which would not exist",
                element(u, v)
            ),
            Conflict::AttributesInUse { u, v, keys } => write!(
                f,
                "{} cannot be removed: {} attribute(s) the change does not remove would be lost",
                element(u, v),
                keys.len()
            ),
        }
    }
}

/// One edge entry of a change set: `(u, v, before, after)`.
type EdgeEntry<'a> = (&'a str, &'a str, Option<u64>, Option<u64>);

/// What a change set does to a workspace: batches in the order in which they apply, or the reasons
/// not to. An entry that is in conflict is in none of the batches.
struct Plan<'a> {
    conflicts: Vec<Conflict>,
    add_nodes: Vec<&'a str>,
    remove: Vec<(&'a str, &'a str)>,
    reweight: Vec<(&'a str, &'a str, u64)>,
    add: Vec<(&'a str, &'a str, u64)>,
    node_sets: Vec<(&'a str, &'a str, Value)>,
    node_unsets: Vec<(&'a str, &'a str)>,
    edge_sets: Vec<(&'a str, &'a str, &'a str, Value)>,
    edge_unsets: Vec<(&'a str, &'a str, &'a str)>,
    remove_nodes: Vec<&'a str>,
}

impl Graph {
    /// Applies a change set (usually a [`GraphDiff`] from [`crate::diff`] or [`merge_changes`]) to
    /// the working state with the usual three-way rule, key by key, where each changed node or edge
    /// has a value *before* and *after* the change (absent/present for nodes, absent or a weight for
    /// edges):
    ///
    /// * the workspace already holds the *after* value: nothing to do;
    /// * the workspace holds the *before* value: the change is applied;
    /// * anything else: [`Conflict::Edge`].
    ///
    /// The result must also be a valid graph: an edge the change adds or keeps needs both
    /// endpoints (one [`Conflict::MissingEndpoint`] per missing endpoint), and a node the change
    /// removes must not keep edges the change does not remove ([`Conflict::NodeInUse`]).
    /// Attribute changes follow the same rule per attribute ([`Conflict::Attribute`]); an
    /// attribute the change sets needs its node or edge to exist afterwards
    /// ([`Conflict::MissingAttributeTarget`]), and a node or edge the change removes must not lose
    /// attributes the change does not remove ([`Conflict::AttributesInUse`]: one side edited what
    /// the other deleted; a node can be in use both ways). Every conflict is collected before
    /// anything is modified: either every change is applied or, with any conflict, nothing is and
    /// [`Error::MergeConflict`] lists all conflicts. Applying the same change set twice is a
    /// no-op the second time. A change set that names a node, an edge or an attribute twice
    /// fails with `DuplicateNode` / `DuplicateEdge` / `DuplicateAttribute`, an empty node ID with
    /// `EmptyNodeId`.
    ///
    /// For a graph that holds RDF, use [`Graph::apply_diff_with`] and [`Nodes::Implied`].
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
        self.apply_diff_with(changes, Nodes::Explicit)
    }

    /// [`Graph::apply_diff`], and `nodes` tells whether nodes are implied by their edges. Always say
    /// so ([`Nodes::Implied`]) for a graph that holds RDF.
    ///
    /// Then weights, parallel edges and attributes follow the same rule with the same conflicts, and
    /// nodes follow from them:
    ///
    /// * an edge that the change adds or keeps brings its ends, and an attribute that it sets brings
    ///   its node;
    /// * a node that the change removes goes if it has no edge and no attribute afterwards, and stays
    ///   otherwise;
    /// * a node that the change does not mention goes, too, if the change takes the last edge or
    ///   attribute that it has.
    ///
    /// So no conflict is about a node ([`Conflict::MissingEndpoint`], [`Conflict::NodeInUse`], and
    /// [`Conflict::MissingAttributeTarget`] and [`Conflict::AttributesInUse`] without a `v`). A node
    /// that stood alone before, without edges and attributes, stays unless the change removes it, and
    /// one that the change adds is there afterwards, with or without an edge.
    ///
    /// Where a directed multigraph holds RDF, each annotation of a triple without blank nodes is an
    /// element, too. It is the same one in the edge of its triple, where a version keeps the only
    /// annotation, and in triples of a blank reifier, where it keeps several ([`crate::rdf`]): it goes
    /// if the change removes it and comes if the change adds it, and the result has the form that
    /// loading its triples gives. There is a conflict where the edge of the triple has three different
    /// values, as above, unless all three have the triple and an annotation from before the change is
    /// still there, in the workspace or after the change: then the two have changed different ones. A
    /// graph without `rdf:reifies` edges to triple terms has nothing of the kind.
    ///
    /// ```
    /// use chronograph_core::{Conflict, Error, Graph, Nodes, diff};
    ///
    /// let mut g = Graph::directed();
    /// g.add_nodes(["a", "b", "c"])?;
    /// g.add_edges([("a", "b", 1), ("a", "c", 1)])?;
    /// let base = g.commit("base");
    /// let mut other = base.branch();
    /// other.remove_node("b")?;
    /// let patch = diff(&base, &other.commit("nothing about b"))?;
    ///
    /// let mut w = base.branch();
    /// w.add_edge("b", "c", 1)?;
    /// w.remove_edge("a", "c")?;
    /// let refused = w.apply_diff(&patch);
    /// assert!(matches!(refused, Err(Error::MergeConflict(c)) if matches!(c[..], [Conflict::NodeInUse { .. }])));
    /// w.apply_diff_with(&patch, Nodes::Implied)?;
    /// assert_eq!(w.commit("both").edges(), [("b".into(), "c".into(), 1)]);
    /// assert!(!w.has_node("a")); // its last edge is gone
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn apply_diff_with<'r>(
        &mut self,
        changes: &GraphDiff,
        options: impl Into<MergeOptions<'r>>,
    ) -> Result<()> {
        self.combine(changes, Theirs::Changes(changes), &mut options.into())
            .map(drop)
    }

    /// [`Graph::apply_diff_with`] for changes of `theirs`. Whether a conflict was settled.
    pub(crate) fn combine(
        &mut self,
        changes: &GraphDiff,
        theirs: Theirs<'_>,
        options: &mut MergeOptions<'_>,
    ) -> Result<bool> {
        let nodes = options.nodes;
        if nodes == Nodes::Implied && self.lineage.multi && self.is_directed() && !self.unlocked {
            let now = Reader::of_graph(self);
            let records = changes.edge_attr_changes.iter();
            let records = records.map(|(u, v, key, before, after)| ([u, v, key], [before, after]));
            if let Some(settled) = annotations::settle(records, &now, Vec::new()) {
                // What is wrong with the change set must be said about the whole of it.
                self.plan_multi(changes, nodes)?;
                let mut changes = changes.clone();
                settled.put_into(&mut changes, &now);
                return self.apply_settled(&changes, theirs, options);
            }
        }
        self.apply_settled(changes, theirs, options)
    }

    /// [`Graph::apply_diff_with`] for a change set in which annotations have been settled
    /// ([`annotations`]), if there are any: element by element.
    pub(crate) fn apply_elements(&mut self, changes: &GraphDiff, nodes: Nodes) -> Result<()> {
        if self.lineage.multi && !self.unlocked {
            // Parallel edges are records; the projected edges follow from them.
            let plan = self.plan_multi(changes, nodes)?;
            return self.unlocked(|g| g.apply_elements(&plan, nodes));
        }
        let plan = self.plan(changes, nodes)?;
        if !plan.conflicts.is_empty() {
            return Err(Error::MergeConflict(plan.conflicts));
        }

        // Apply: every batch below is valid by construction; the transaction keeps the call
        // all-or-nothing regardless.
        self.transaction(|g| {
            g.add_nodes(plan.add_nodes)?;
            g.remove_edges(plan.remove)?;
            g.set_weights(plan.reweight)?;
            g.add_edges(plan.add)?;
            g.set_node_attrs(plan.node_sets)?;
            g.remove_node_attrs(plan.node_unsets)?;
            g.set_edge_attrs(plan.edge_sets)?;
            g.remove_edge_attrs(plan.edge_unsets)?;
            g.remove_nodes(plan.remove_nodes)
        })
    }

    /// Compares a change set with the workspace, whose edges it may change ([`Graph::plan_multi`]).
    fn plan<'a>(&self, changes: &'a GraphDiff, nodes: Nodes) -> Result<Plan<'a>> {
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
                cancel::poll();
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
            cancel::poll();
            if u.is_empty() || v.is_empty() {
                return Err(Error::EmptyNodeId);
            }
            if !touched.insert(key(u, v)) {
                return Err(Error::DuplicateEdge(u.to_string(), v.to_string()));
            }
        }
        // Attribute changes: every attribute at most once, values within the nesting limit.
        let mut node_attr_keys: HashSet<(&str, &str)> = HashSet::new();
        for (n, k, before, after) in &changes.node_attr_changes {
            cancel::poll();
            if n.is_empty() {
                return Err(Error::EmptyNodeId);
            }
            for value in [before, after].into_iter().flatten() {
                check_value(value)?;
            }
            if !node_attr_keys.insert((n, k)) {
                return Err(Error::DuplicateAttribute {
                    target: node_target(n),
                    key: k.to_string(),
                });
            }
        }
        let mut edge_attr_keys: HashSet<((String, String), &str)> = HashSet::new();
        for (u, v, k, before, after) in &changes.edge_attr_changes {
            cancel::poll();
            if u.is_empty() || v.is_empty() {
                return Err(Error::EmptyNodeId);
            }
            for value in [before, after].into_iter().flatten() {
                check_value(value)?;
            }
            if !edge_attr_keys.insert((key(u, v), k)) {
                return Err(Error::DuplicateAttribute {
                    target: edge_target(u, v),
                    key: k.to_string(),
                });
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
            cancel::poll();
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
            if after.is_some() && nodes == Nodes::Explicit {
                kept.insert(key(u, v));
                // Every distinct missing endpoint is its own conflict (a self-loop's once). In a multigraph,
                // an edge whose weight follows from a parallel edge that is left, although the change
                // removes a node of it, is what keeps this node in use.
                let ends: &[&str] = if u == v { &[u] } else { &[u, v] };
                let is_left =
                    |n: &str| self.lineage.multi && ours.is_some() && self.find(n).is_some();
                let mut missing = false;
                for &node in ends.iter().filter(|n| !exists_after(n) && !is_left(n)) {
                    conflicts.push(Conflict::MissingEndpoint {
                        u: u.to_string(),
                        v: v.to_string(),
                        node: node.to_string(),
                    });
                    missing = true;
                }
                if missing {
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

        // Attributes follow the same three-way rule; a node or edge the change removes takes its
        // attributes with it, so their removal needs no separate step.
        let edge_after: HashMap<(String, String), bool> = edges
            .iter()
            .map(|&(u, v, _, after)| (key(u, v), after.is_some()))
            .collect();
        let edge_exists_after = |u: &str, v: &str| {
            edge_after
                .get(&key(u, v))
                .copied()
                .unwrap_or_else(|| current(u, v).is_some())
        };
        let node_attrs_now = |n: &str| self.find(n).and_then(|h| self.state.node_attr_map(h));
        let edge_attrs_now = |u: &str, v: &str| match (self.find(u), self.find(v)) {
            (Some(hu), Some(hv)) if self.state.edge_weight(hu, hv, &names).is_some() => {
                self.state.edge_attr_map(self.key(hu, hv))
            }
            _ => None,
        };
        let mut node_sets: Vec<(&str, &str, Value)> = Vec::new();
        let mut node_unsets: Vec<(&str, &str)> = Vec::new();
        // Keys whose removal the change accounts for (removed, or conflicting and reported).
        let mut node_keys_handled: HashSet<(&str, &str)> = HashSet::new();
        for (n, k, before, after) in &changes.node_attr_changes {
            cancel::poll();
            let ours = node_attrs_now(n).and_then(|m| m.get(&**k).cloned());
            if ours != *after && ours != *before {
                node_keys_handled.insert((n, k));
                conflicts.push(Conflict::Attribute {
                    u: n.to_string(),
                    v: None,
                    key: k.to_string(),
                    base: before.clone(),
                    ours,
                    theirs: after.clone(),
                });
                continue;
            }
            match after {
                Some(_) if nodes == Nodes::Explicit && !exists_after(n) => {
                    conflicts.push(Conflict::MissingAttributeTarget {
                        u: n.to_string(),
                        v: None,
                        key: k.to_string(),
                    });
                }
                Some(value) if ours.as_ref() != Some(value) => {
                    node_sets.push((n, k, value.clone()));
                }
                Some(_) => {}
                None => {
                    node_keys_handled.insert((n, k));
                    if ours.is_some() && (nodes == Nodes::Implied || exists_after(n)) {
                        node_unsets.push((n, k));
                    }
                }
            }
        }
        let mut edge_sets: Vec<(&str, &str, &str, Value)> = Vec::new();
        let mut edge_unsets: Vec<(&str, &str, &str)> = Vec::new();
        let mut edge_keys_handled: HashSet<((String, String), &str)> = HashSet::new();
        for (u, v, k, before, after) in &changes.edge_attr_changes {
            cancel::poll();
            let ours = edge_attrs_now(u, v).and_then(|m| m.get(&**k).cloned());
            if ours != *after && ours != *before {
                edge_keys_handled.insert((key(u, v), k));
                conflicts.push(Conflict::Attribute {
                    u: u.to_string(),
                    v: Some(v.to_string()),
                    key: k.to_string(),
                    base: before.clone(),
                    ours,
                    theirs: after.clone(),
                });
                continue;
            }
            match after {
                Some(_) if !edge_exists_after(u, v) => {
                    conflicts.push(Conflict::MissingAttributeTarget {
                        u: u.to_string(),
                        v: Some(v.to_string()),
                        key: k.to_string(),
                    });
                }
                Some(value) if ours.as_ref() != Some(value) => {
                    edge_sets.push((u, v, k, value.clone()));
                }
                Some(_) => {}
                None => {
                    edge_keys_handled.insert((key(u, v), k));
                    if ours.is_some() && edge_exists_after(u, v) {
                        edge_unsets.push((u, v, k));
                    }
                }
            }
        }
        // Removing an edge must not silently drop attributes the change does not remove. An edge with an
        // attribute in conflict is in conflict, too. (In a multigraph, they are edges themselves.)
        let disputed: HashSet<(String, String)> = conflicts
            .iter()
            .filter_map(|conflict| match conflict {
                Conflict::Attribute { u, v: Some(v), .. } if !self.lineage.multi => Some(key(u, v)),
                _ => None,
            })
            .collect();
        remove.retain(|&(u, v)| {
            cancel::poll();
            let lost: Vec<String> = edge_attrs_now(u, v)
                .map(|m| {
                    m.keys()
                        .filter(|k| !edge_keys_handled.contains(&(key(u, v), &***k)))
                        .map(|k| k.to_string())
                        .collect()
                })
                .unwrap_or_default();
            let goes = lost.is_empty() && !disputed.contains(&key(u, v));
            if !lost.is_empty() {
                conflicts.push(Conflict::AttributesInUse {
                    u: u.to_string(),
                    v: Some(v.to_string()),
                    keys: lost,
                });
            }
            goes
        });

        let mut plan = Plan {
            conflicts,
            add_nodes: Vec::new(),
            remove,
            reweight,
            add,
            node_sets,
            node_unsets,
            edge_sets,
            edge_unsets,
            remove_nodes: Vec::new(),
        };
        if nodes == Nodes::Implied {
            self.follow_edges(changes, &mut plan);
            return Ok(plan);
        }
        for n in &changes.added_nodes {
            cancel::poll();
            if self.find(n).is_none() {
                plan.add_nodes.push(&**n);
            }
        }
        for n in &changes.removed_nodes {
            cancel::poll();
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
            let lost: Vec<String> = self
                .state
                .node_attr_map(h)
                .map(|m| {
                    m.keys()
                        .filter(|k| !node_keys_handled.contains(&(&**n, &***k)))
                        .map(|k| k.to_string())
                        .collect()
                })
                .unwrap_or_default();
            // Incident edges and attributes the change keeps are independent reasons not to remove
            // the node; each is reported.
            if remaining.is_empty() && lost.is_empty() {
                plan.remove_nodes.push(&**n);
            }
            if !remaining.is_empty() {
                plan.conflicts.push(Conflict::NodeInUse {
                    node: n.to_string(),
                    edges: remaining.into_iter().collect(),
                });
            }
            if !lost.is_empty() {
                plan.conflicts.push(Conflict::AttributesInUse {
                    u: n.to_string(),
                    v: None,
                    keys: lost,
                });
            }
        }
        Ok(plan)
    }

    /// The reasons why a change set cannot be applied.
    pub(crate) fn conflicts(&self, changes: &GraphDiff, nodes: Nodes) -> Result<Vec<Conflict>> {
        let records;
        let changes = if self.lineage.multi {
            records = self.plan_multi(changes, nodes)?;
            &records
        } else {
            changes
        };
        Ok(self.plan(changes, nodes)?.conflicts)
    }

    /// The nodes that come and those that go with a change set, sorted, if they follow from its edges
    /// and attributes. What is in conflict does not count.
    fn implied_nodes(&self, changes: &GraphDiff) -> Result<[Vec<Arc<str>>; 2]> {
        let records;
        let changes = if self.lineage.multi {
            records = self.plan_multi(changes, Nodes::Implied)?;
            &records
        } else {
            changes
        };
        let Plan {
            add_nodes,
            remove_nodes,
            ..
        } = self.plan(changes, Nodes::Implied)?;
        Ok([add_nodes, remove_nodes].map(|mut nodes| {
            cancel::sort(&mut nodes);
            nodes.into_iter().map(Arc::from).collect()
        }))
    }

    /// Completes a plan with the nodes that come and go, where they follow from its edges and
    /// attributes. It takes the numbers of edges and attributes that a node has and loses, so the work
    /// does not depend on how many a node keeps.
    fn follow_edges<'a>(&self, changes: &'a GraphDiff, plan: &mut Plan<'a>) {
        let ticker = Ticker::new();
        let named = |list: &'a [Arc<str>]| list.iter().map(|n| &**n);
        // Each node once, in the order of the lists.
        let ends = plan.add.iter().flat_map(|&(u, v, _)| [u, v]);
        let targets = plan.node_sets.iter().map(|&(n, ..)| n);
        let mut held: HashSet<&str> = HashSet::new();
        let new = named(&changes.added_nodes).chain(ends).chain(targets);
        let new = new.filter(|n| {
            ticker.tick();
            held.insert(n) && self.find(n).is_none()
        });
        plan.add_nodes = new.collect();

        let mut lost: HashMap<&str, [usize; 2]> = HashMap::new();
        for &(u, v) in &plan.remove {
            ticker.tick();
            lost.entry(u).or_default()[0] += 1;
            // A directed edge from a node to itself is in both of its lists.
            if u != v || self.is_directed() {
                lost.entry(v).or_default()[0] += 1;
            }
        }
        for &(n, _) in &plan.node_unsets {
            ticker.tick();
            lost.entry(n).or_default()[1] += 1;
        }
        let keeps_nothing = |n: &str| {
            let has = self.find(n).map(|h| {
                let edges = self.state.out(h).len() + self.state.inc(h).len();
                [edges, self.state.node_attr_map(h).map_or(0, |m| m.len())]
            });
            !held.contains(n) && has == Some(lost.get(n).copied().unwrap_or_default())
        };
        let ends = plan.remove.iter().flat_map(|&(u, v)| [u, v]);
        let targets = plan.node_unsets.iter().map(|&(n, _)| n);
        let mut seen: HashSet<&str> = HashSet::new();
        let gone = named(&changes.removed_nodes).chain(ends).chain(targets);
        let gone = gone.filter(|n| {
            ticker.tick();
            seen.insert(n) && keeps_nothing(n)
        });
        plan.remove_nodes = gone.collect();
    }
}

/// Three-way merge: a new commit on top of `ours` (its only parent, so lineages stay trees) that also
/// contains what `theirs` has changed since the version that the two have in common. A node, weight
/// or attribute changed on one side only takes that side's value, one changed identically on both
/// sides is fine, and one changed differently on both sides is a conflict, as is a combination that
/// is not a valid graph: the call then fails with [`Error::MergeConflict`] listing every
/// [`Conflict`]. Merging an ancestor of `ours` changes nothing; merging a descendant yields its
/// content. `UnrelatedLineage` for versions without a common ancestor.
///
/// The merge commit records `theirs` as the version it merged, and contains it from then on, with
/// its history: [`crate::revert`] can undo the commits that it brought in, and a
/// [`crate::Repository`] stores them with it. A merge starts from the version that both sides contain
/// and that contains every other such version ([`merge_bases`]). So a branch can be merged again and
/// again. Only what is new comes, and what `ours` has undone since stays undone (to have it after
/// all, revert the commit that undid it). Without earlier merges that version is the
/// [`crate::common_ancestor`], which knows parents only, like all of ancestry.
///
/// Branches that have merged each other, neither with the other one's merge, have several such
/// versions. Then every node, weight and attribute has a base of its own: what a merge of these
/// versions would give it, so as a rule its latest value among them. It has none where they have
/// changed it in different ways, and then it is a conflict unless both sides have the same value.
/// [`merge_changes`] tells beforehand what a merge changes. `LimitExceeded` if two branches have
/// merged each other about 100 times and both had changed one element each time, without a conflict:
/// then it takes too long to find its base.
///
/// For versions that hold RDF, use [`merge_with`] and [`Nodes::Implied`].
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
    merge_with(ours, theirs, message, None, Nodes::Explicit)
}

/// [`merge`] with a caller-supplied timestamp for the merge commit ([`Graph::commit_at`]:
/// [`crate::Error::TimeOrder`] if it is earlier than the time of `ours`).
pub fn merge_at(
    ours: &Snapshot,
    theirs: &Snapshot,
    message: &str,
    timestamp: i64,
) -> Result<Snapshot> {
    merge_with(ours, theirs, message, Some(timestamp), Nodes::Explicit)
}

/// [`merge`], or [`merge_at`] if there is a `timestamp`, and `nodes` tells whether nodes are implied
/// by their edges ([`Graph::apply_diff_with`]). Always say so for versions that hold RDF:
///
/// * Two versions without nodes that stand alone (that have neither edges nor attributes) give a merge
///   without them. So the merge of two versions that [`crate::rdf::serialize`] writes can be written,
///   too.
/// * What the two sides have done with single triples and with single annotations decides, whatever
///   other triples have the same terms, and in whichever form a version keeps the annotations. It is a
///   conflict only if both have changed the same triple or its only annotation in different ways.
/// * The other way round, `merge_with(theirs, ours, ..)` gives the same content or the same conflicts.
///
/// [`crate::rebase`] and the others that make a merge again do so with the rule that it was made with,
/// also after a [`crate::Repository`] has loaded it.
///
/// ```
/// use chronograph_core::rdf::{self, Format, ParseOptions, Prefixes};
/// use chronograph_core::sparql::{self, UpdateOptions};
/// use chronograph_core::{Nodes, Snapshot, merge, merge_with};
///
/// let update = |on: &Snapshot, text: &str| -> Result<Snapshot, chronograph_core::Error> {
///     let mut w = on.branch();
///     sparql::update(&mut w, text, &UpdateOptions::default())?;
///     Ok(w.commit(text))
/// };
/// let doc = r#"<urn:x> <urn:p> "a", "b" . <urn:y> <urn:p> "c" ."#;
/// let base = rdf::parse(doc, Format::Turtle, &ParseOptions::default(), "base")?;
/// let one = update(&base, r#"DELETE DATA { <urn:x> <urn:p> "a" . <urn:y> <urn:p> "c" }"#)?;
/// let two = update(&base, r#"DELETE DATA { <urn:x> <urn:p> "b" }; INSERT DATA { <urn:y> <urn:q> "d" }"#)?;
///
/// assert!(merge(&one, &two, "merge").is_err()); // one has no y, and two adds a triple with it
/// let both = merge_with(&one, &two, "merge", None, Nodes::Implied)?;
/// let text = rdf::serialize(&both, Format::NTriples, &Prefixes::new())?;
/// assert_eq!(text, "<urn:y> <urn:q> \"d\" .\n"); // and neither has a triple of x left
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn merge_with<'r>(
    ours: &Snapshot,
    theirs: &Snapshot,
    message: &str,
    timestamp: Option<i64>,
    options: impl Into<MergeOptions<'r>>,
) -> Result<Snapshot> {
    make_merge(
        ours,
        None,
        theirs,
        &mut options.into(),
        |g| match timestamp {
            Some(t) => g.commit_at(message, t),
            None => Ok(g.commit(message)),
        },
    )
}

/// Merges `theirs` into `ours` with a commit made by `commit`. For `also` see [`incoming`].
pub(crate) fn make_merge(
    ours: &Snapshot,
    also: Option<First<'_>>,
    theirs: &Snapshot,
    options: &mut MergeOptions<'_>,
    commit: impl FnOnce(&mut Graph) -> Result<Snapshot>,
) -> Result<Snapshot> {
    make_merge_and(ours, also, theirs, options, |_, _, _| Ok(false), commit)
}

/// [`make_merge`], and the merge makes changes itself, beside the change set that it brings: `own` tells
/// whether.
pub(crate) fn make_merge_and(
    ours: &Snapshot,
    also: Option<First<'_>>,
    theirs: &Snapshot,
    options: &mut MergeOptions<'_>,
    own: impl FnOnce(&mut Graph, &GraphDiff, &mut MergeOptions<'_>) -> Result<bool>,
    commit: impl FnOnce(&mut Graph) -> Result<Snapshot>,
) -> Result<Snapshot> {
    let incoming = incoming(ours, also, theirs, options.nodes)?;
    let explained = incoming.explained && incoming.plain;
    let expected = incoming.expected(ours);
    let mut g = ours.branch().draft();
    let changes = incoming.changes(ours, theirs);
    let settled = g.apply_settled(&changes, Theirs::Version(&|| theirs.clone()), options)?;
    let settled = own(&mut g, &changes, options)? || settled;
    let own = if explained && !settled {
        Some(expected.others(ours, &g))
    } else if settled || also.is_some() {
        // The commit does not tell what `also` was, nor what somebody has decided. So it is a merge without that,
        // if one gives the same. Otherwise what has been decided is a change of the merge itself.
        let other = match options.nodes {
            Nodes::Explicit => Nodes::Implied,
            Nodes::Implied => Nodes::Explicit,
        };
        // (By its own rule, a merge that is not made again has had a conflict.)
        let rules = if also.is_some() { &RULES } else { &[other][..] };
        explain(&g.delta(), ours, theirs, rules).and_then(|(_, own)| own)
    } else {
        None
    };
    g.merging = Some(Merging::new(theirs, own));
    commit(&mut g)
}

/// The rules by which a merge can have been made. The first one that gives its content counts.
pub(crate) const RULES: [Nodes; 2] = [Nodes::Explicit, Nodes::Implied];

/// How a merge of `theirs` into `ours` comes to the changes `made` without a conflict, if it does: by which of
/// `rules`, and what it has changed itself then, provided that everything else comes from a commit
/// ([`VersionMeta::explained`]). Neither a repository nor a version knows how a merge was made, so what gives the
/// same is what counts.
///
/// [`VersionMeta::explained`]: crate::version::VersionMeta::explained
pub(crate) fn explain(
    made: &CommitDelta,
    ours: &Snapshot,
    theirs: &Snapshot,
    rules: &[Nodes],
) -> Option<(Nodes, Option<Own>)> {
    rules.iter().find_map(|&nodes| {
        let incoming = incoming(ours, None, theirs, nodes).ok()?;
        let (explained, expected) = (incoming.explained, incoming.expected(ours));
        let mut g = ours.branch().draft();
        let changes = incoming.changes(ours, theirs);
        g.apply_elements(&changes, nodes).ok()?;
        let is_same = g.delta().changes_the_same(made);
        is_same.then(|| (nodes, explained.then(|| expected.others(ours, &g))))
    })
}

/// The versions that a [`merge()`] of `a` and `b` starts from: those that both contain and that no
/// other such version contains. A version contains itself, the history of its parent and, for a merge,
/// the history of the version it merged. That is one version as a rule, and the
/// [`crate::common_ancestor`] if neither side has merged anything since. There are several, newest
/// first, where branches have merged each other and neither merge contains the other one.
/// `UnrelatedLineage` if there is none.
///
/// The cost is that of the walk back from both, which visits the versions newer than the result.
///
/// ```
/// use chronograph_core::{Graph, common_ancestor, merge, merge_bases};
///
/// let mut main = Graph::directed();
/// let root = main.commit("root");
/// let mut feature = root.branch();
/// let first = feature.commit("first");
/// let merged = merge(&main.commit("work"), &first, "merge the first part")?;
/// let second = feature.commit("second");
/// assert_eq!(merge_bases(&merged, &second)?, [first.version_id()]);
/// assert_eq!(common_ancestor(&merged, &second)?, root.version_id());
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn merge_bases(a: &Snapshot, b: &Snapshot) -> Result<Vec<VersionId>> {
    if !a.same_lineage(b) {
        return Err(Error::UnrelatedLineage);
    }
    let best = best_common(&[&a.inner.meta], &b.inner.meta);
    if best.is_empty() {
        return Err(Error::UnrelatedLineage);
    }
    let mut best: Vec<VersionId> = best.into_iter().map(|v| v.id()).collect();
    best.sort_unstable_by(|a, b| b.cmp(a));
    Ok(best)
}

/// What a [`merge()`] of `theirs` into `ours` changes in `ours`: the difference between `ours` and the
/// merged version, or what the merge cannot decide. A change that is a conflict does not begin at
/// the value in `ours` but at the base that the two sides have ([`merge_bases`]; see [`Conflict`]).
/// So [`Graph::apply_diff`] of this change set on a branch of `ours` gives the content of the merge,
/// or its conflicts, and some of the changes can be taken out before. `UnrelatedLineage` for
/// versions without a common ancestor.
///
/// ```
/// use chronograph_core::{Graph, merge, merge_changes, revert};
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b"])?;
/// let root = g.commit("root");
/// let mut feature = root.branch();
/// feature.add_edge("a", "b", 2)?;
/// let first = feature.commit("an edge");
/// feature.add_node("c")?;
/// let second = feature.commit("a node");
///
/// let merged = merge(&root, &first, "merge the edge")?;
/// let without = revert(&merged, first.version_id(), "no edge after all")?;
/// let changes = merge_changes(&without, &second)?;
/// assert!(changes.added_edges.is_empty()); // merged before, and undone since
/// assert_eq!(changes.added_nodes, ["c".into()]);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn merge_changes(ours: &Snapshot, theirs: &Snapshot) -> Result<GraphDiff> {
    merge_changes_with(ours, theirs, Nodes::Explicit)
}

/// [`merge_changes`] for [`merge_with`]: what a merge changes, or cannot decide, where `nodes` tells
/// whether nodes are implied by their edges. The nodes that it lists are those that come and go with
/// everything else in the change set that is not in conflict. [`Graph::apply_diff_with`] of it, with
/// the same `nodes`, on a branch of `ours` gives the content of the merge, or its conflicts.
///
/// Without `Nodes::Implied` here, that holds only as long as [`merge_bases`] finds one version.
/// Otherwise the change set can add a node without its edges, because each element is decided by
/// itself.
pub fn merge_changes_with<'r>(
    ours: &Snapshot,
    theirs: &Snapshot,
    options: impl Into<MergeOptions<'r>>,
) -> Result<GraphDiff> {
    let mut options = options.into();
    let nodes = options.nodes;
    let incoming = incoming(ours, None, theirs, nodes)?.beyond(ours);
    let mut changes = incoming.changes(ours, theirs);
    let now = ours.branch();
    if options.settles() {
        let conflicts = now.conflicts(&changes, nodes)?;
        if !conflicts.is_empty() {
            let version = || theirs.clone();
            let theirs = Theirs::Version(&version);
            changes = now.settled(&changes, conflicts, theirs, &mut options)?;
            if ours.is_multigraph() {
                changes = now.plan_multi(&changes, nodes)?; // with the edges that follow
            }
        }
    }
    if nodes == Nodes::Implied {
        [changes.added_nodes, changes.removed_nodes] = now.implied_nodes(&changes)?;
    }
    Ok(changes)
}
